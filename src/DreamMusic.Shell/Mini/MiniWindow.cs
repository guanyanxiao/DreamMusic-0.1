using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Windows.Forms;

namespace DreamMusic.Shell;

/// <summary>
/// 迷你播放条：完全独立于主窗口的置顶小窗（逻辑尺寸 380x52）。
/// 平时只剩「封面 + 歌名 + 上一首/播放/下一首」，鼠标移上去才浮出玻璃底、歌手行、
/// 词/展开/关闭和底部七彩进度线；标题放不下时缓慢来回滚动。
///
/// 全部是分层窗口自绘（CreateDIBSection + UpdateLayeredWindow），和桌面歌词同一套路，
/// 不再多起一个 WebView2 进程 —— 这条就是给"省电"准备的，不能自己先吃掉性能。
///
/// 重绘只跟"看不看得见"走：窗口不可见就停表，鼠标不在、歌也没变就不画。
/// 显示与否跟主窗口的最小化状态无关：主窗收进托盘，迷你条照样跑，也可以单独开。
/// </summary>
public sealed class MiniWindow : Form
{
    private const int WS_EX_LAYERED = 0x00080000;
    private const int WS_EX_TOOLWINDOW = 0x00000080;
    private const int WS_EX_NOACTIVATE = 0x08000000;
    private const int ULW_ALPHA = 0x00000002;

    private const int BtnPrev = 1;
    private const int BtnPlay = 2;
    private const int BtnNext = 3;
    private const int BtnLyric = 4;
    private const int BtnOpen = 5;
    private const int BtnClose = 6;

    private const float DW = 380f;
    private const float DH = 52f;

    private static readonly Color[] Rainbow =
    [
        Color.FromArgb(255, 45, 85),
        Color.FromArgb(255, 138, 0),
        Color.FromArgb(255, 230, 0),
        Color.FromArgb(43, 232, 107),
        Color.FromArgb(0, 194, 255),
        Color.FromArgb(106, 92, 255),
        Color.FromArgb(255, 45, 85),
    ];

    private static readonly float[] RainbowPos = [0f, 0.167f, 0.333f, 0.5f, 0.667f, 0.833f, 1f];

    private readonly PlayerBridge _bridge;
    private readonly System.Windows.Forms.Timer _tick = new() { Interval = 500 };
    private readonly MiniPrefs _prefs = MiniPrefs.Load();
    private readonly List<(RectangleF Rect, int Id)> _hits = [];

    private Bitmap? _bmp;
    private Graphics? _g;
    private Bitmap? _measureBmp;
    private Graphics? _measure;
    private IntPtr _memDc, _dib, _oldDib, _dibBits;
    private int _dibW, _dibH;
    private Rectangle _screenRect;

    private float _s = 1f;
    private float _fontScale = -1f;
    private Font? _fTitle, _fArtist, _fWord;

    private int _fade;
    private int _hot = -1;
    private int _pressed = -1;
    private bool _dragging;
    private bool _moved;
    private Point _dragCursor, _dragOrigin;
    private bool _menuOpen;

    private string _key = "";
    private string _lastTitle = "";
    private float _marquee, _overflow, _marqueeDir = 1f;


    private byte[]? _coverBytes;
    private Image? _cover;

    public MiniWindow(PlayerBridge bridge)
    {
        _bridge = bridge;

        FormBorderStyle = FormBorderStyle.None;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        TopMost = _prefs.Pinned;
        Text = "梦之音乐 · 迷你条";
        BackColor = Color.Black;
        DoubleBuffered = true;
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer
                 | ControlStyles.UserPaint, true);

        _tick.Tick += (_, _) => Tick();

        MouseMove += OnMouseMove;
        MouseDown += OnMouseDown;
        MouseUp += OnMouseUp;
        MouseLeave += (_, _) => { if (!_dragging) { _hot = -1; } };
        MouseDoubleClick += (_, _) => _bridge.ShowMainWindow();
    }

    protected override CreateParams CreateParams
    {
        get
        {
            var cp = base.CreateParams;
            cp.ExStyle |= WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            return cp;
        }
    }

    public bool IsOpen => !IsDisposed && Visible;

    // ---------------- 尺寸与位置 ----------------

    private void Relayout()
    {
        _s = DeviceDpi / 96f;
        EnsureFonts();

        var w = Math.Clamp(DesiredWidth(), (int)(216 * _s), (int)(392 * _s));
        var h = (int)Math.Round(DH * _s);

        var wa = Screen.PrimaryScreen?.WorkingArea ?? new Rectangle(0, 0, 1600, 1000);
        var x = _prefs.Left;
        var y = _prefs.Top;

        if (x < 0 || y < 0 || !IsOnAnyScreen(x, y))
        {
            // 右端留出展开三个附加按钮的位置，免得鼠标一上去就被屏幕边挡住
            x = wa.Right - (int)Math.Round(392 * _s) - (int)Math.Round(24 * _s);
            y = wa.Bottom - h - (int)Math.Round(18 * _s);

            // 有些虚拟桌面 / 自动隐藏场景下 WorkingArea 不排除任务栏，
            // 那就直接问系统要任务栏矩形，停在它上面，别压在时钟上。
            var tb = TaskbarRect();
            if (tb is { Height: > 0 } && tb.Value.Top > wa.Top + h && y + h > tb.Value.Top)
                y = tb.Value.Top - h - (int)Math.Round(10 * _s);
        }

        x = Math.Clamp(x, wa.Left, Math.Max(wa.Left, wa.Right - w));
        y = Math.Clamp(y, wa.Top, Math.Max(wa.Top, wa.Bottom - h));

        SetBounds(x, y, Math.Max(120, w), Math.Max(40, h));

    }

    /// <summary>字体只跟着 DPI 变，别在每帧里 new Font。</summary>
    private void EnsureFonts()
    {
        if (_fTitle != null && Math.Abs(_fontScale - _s) < 0.001f) return;

        _fTitle?.Dispose();
        _fArtist?.Dispose();
        _fWord?.Dispose();
        _fTitle = new Font("Microsoft YaHei UI", 13f * _s, FontStyle.Bold, GraphicsUnit.Pixel);
        _fArtist = new Font("Microsoft YaHei UI", 10.5f * _s, FontStyle.Regular, GraphicsUnit.Pixel);
        _fWord = new Font("Microsoft YaHei UI", 10f * _s, FontStyle.Bold, GraphicsUnit.Pixel);
        _fontScale = _s;
    }

    /// <summary>任务栏矩形（主屏）。拿不到就返回 null。</summary>
    private static Rectangle? TaskbarRect()
    {
        try
        {
            var data = new APPBARDATA { cbSize = Marshal.SizeOf<APPBARDATA>() };
            if (SHAppBarMessage(5 /* ABM_GETTASKBARPOS */, ref data) == IntPtr.Zero) return null;
            var r = data.rc;
            return new Rectangle(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top);
        }
        catch
        {
            return null;
        }
    }

    private static bool IsOnAnyScreen(int x, int y)
    {
        foreach (var s in Screen.AllScreens)
            if (s.WorkingArea.Contains(new Point(x, y))) return true;
        return false;
    }

    protected override void OnDpiChanged(DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        Relayout();
        _forceRedraw();
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        Relayout();
        _fade = 0;
        _hot = -1;
        _tick.Start();
        Redraw();
    }

    protected override void OnVisibleChanged(EventArgs e)
    {
        base.OnVisibleChanged(e);
        if (Visible)
        {
            if (!_tick.Enabled) _tick.Start();
            Redraw();
        }
        else
        {
            // 看不见就彻底停表：这条是给"省电"用的，不能自己偷偷空转
            _tick.Stop();
            _fade = 0;
            _hot = -1;
        }
    }

    /// <summary>
    /// 条宽跟着内容走：短歌名就是一条短条，不做固定 380 留一大片空白。
    /// 悬停时按渐显比例往左让出三个附加按钮的宽度（右端不动，按钮不跳）。
    /// </summary>
    private int DesiredWidth()
    {
        EnsureFonts();
        if (_measure == null)
        {
            _measureBmp = new Bitmap(4, 4);
            _measure = Graphics.FromImage(_measureBmp);
        }

        var title = _bridge.NowTitle;
        if (string.IsNullOrWhiteSpace(title)) title = "梦之音乐";
        var tw = _measure!.MeasureString(title, _fTitle!).Width / Math.Max(0.1f, _s);

        var tone = Math.Clamp((_fade - 10) / 60f, 0f, 1f);
        var baseW = 10 + 32 + 10 + Math.Min(tw, 160) + 12 + (26 * 3 + 3 * 2) + 9;
        var extraW = 12 + 20 * 3 + 2 * 2 + 9;

        return (int)Math.Round((baseW + extraW * tone) * _s);
    }

    private void FitWidth()
    {
        if (!IsHandleCreated || _dragging) return;

        var want = Math.Clamp(DesiredWidth(), (int)(216 * _s), (int)(392 * _s));
        if (Math.Abs(want - Width) < 2) return;

        var wa = Screen.FromPoint(new Point(Left + Width / 2, Top + Height / 2)).WorkingArea;
        var x = Left;
        if (x + want > wa.Right) x = Math.Max(wa.Left, wa.Right - want);

        SetBounds(x, Top, want, Height);
        _key = "";
    }

    // ---------------- 计时 ----------------

    private void Tick()
    {
        if (!IsHandleCreated || !Visible) return;

        var cursor = Cursor.Position;
        var local = new Point(cursor.X - _screenRect.X, cursor.Y - _screenRect.Y);
        var inside = _screenRect.Width > 0 && _screenRect.Contains(cursor);

        if (_dragging) inside = true;

        var target = inside || _menuOpen ? 100 : 0;
        if (_fade != target)
            _fade = _fade < target ? Math.Min(target, _fade + 40) : Math.Max(target, _fade - 30);

        // 悬停时才快跑（滚标题、渐显），静止时 500ms 一眼就够
        var want = inside || _fade > 0 ? 80 : 500;
        if (_tick.Interval != want) _tick.Interval = want;

        if (inside) _hot = HitTest(local); else if (!_menuOpen) _hot = -1;

        if (_overflow > 0.5f && _fade > 50)
        {
            _marquee += 1.3f * _s * _marqueeDir;
            if (_marquee >= _overflow + 8 * _s) { _marquee = _overflow + 8 * _s; _marqueeDir = -1; }
            if (_marquee <= 0) { _marquee = 0; _marqueeDir = 1; }
        }

        FitWidth();

        var key = BuildKey();
        if (key != _key) { _key = key; Redraw(); }
    }

    private string BuildKey()
    {
        var dur = _bridge.DurationMs;
        var pos = dur > 0 ? (int)(_bridge.PositionMs * 100.0 / dur) : 0;
        return string.Join('|',
            _bridge.NowTitle, _bridge.NowArtist, _bridge.IsPlaying, pos,
            _fade, _hot, _pressed, (int)_marquee, Width, Height);
    }

    private void _forceRedraw()
    {
        _key = "";
        Redraw();
    }

    // ---------------- 鼠标 ----------------

    private void OnMouseMove(object? sender, MouseEventArgs e)
    {
        if (_dragging)
        {
            var d = Cursor.Position;
            var dx = d.X - _dragCursor.X;
            var dy = d.Y - _dragCursor.Y;
            if (!_moved && Math.Abs(dx) + Math.Abs(dy) > 3) _moved = true;
            if (_moved)
            {
                Location = new Point(_dragOrigin.X + dx, _dragOrigin.Y + dy);
                PushAt(Location);
            }
            return;
        }

        var hot = HitTest(e.Location);
        if (hot != _hot) { _hot = hot; Redraw(); }
    }

    private void OnMouseDown(object? sender, MouseEventArgs e)
    {
        if (e.Button == MouseButtons.Right) { ShowMenu(); return; }
        if (e.Button != MouseButtons.Left) return;

        var id = HitTest(e.Location);
        if (id > 0)
        {
            _pressed = id;
            Redraw();
            return;
        }

        _dragging = true;
        _moved = false;
        _dragCursor = Cursor.Position;
        _dragOrigin = Location;

    }

    private void OnMouseUp(object? sender, MouseEventArgs e)
    {
        if (e.Button == MouseButtons.Right) return;

        if (_dragging)
        {
            _dragging = false;
            if (_moved) SnapAndSave();
            _hot = HitTest(e.Location);
            Redraw();
            return;
        }

        var id = _pressed;
        _pressed = -1;
        if (id > 0 && HitTest(e.Location) == id) Fire(id);
        else Redraw();
    }

    private int HitTest(Point p)
    {
        foreach (var (rect, id) in _hits)
            if (rect.Contains(p)) return id;
        return -1;
    }

    private void Fire(int id)
    {
        switch (id)
        {
            case BtnPrev: _bridge.PrevTrack(); break;
            case BtnPlay: _bridge.TogglePlay(); break;
            case BtnNext: _bridge.NextTrack(); break;
            case BtnLyric: _bridge.ToggleDesktopLyric(); break;
            case BtnOpen: _bridge.ShowMainWindow(); break;
            case BtnClose: Hide(); break;
        }
        _key = "";
    }

    private void SnapAndSave()
    {
        var wa = Screen.FromPoint(new Point(Left + Width / 2, Top + Height / 2)).WorkingArea;
        var snap = 18 * _s;
        var x = Left;
        var y = Top;

        if (Math.Abs(x - wa.Left) < snap) x = wa.Left;
        if (Math.Abs(wa.Right - (x + Width)) < snap) x = wa.Right - Width;
        if (Math.Abs(y - wa.Top) < snap) y = wa.Top;
        if (Math.Abs(wa.Bottom - (y + Height)) < snap) y = wa.Bottom - Height;


        Location = new Point(x, y);
        _prefs.Left = x;
        _prefs.Top = y;
        _prefs.Save();
        PushAt(Location);
    }

    private void ShowMenu()
    {
        var bg = Color.FromArgb(22, 22, 28);
        var fg = Color.FromArgb(238, 236, 231);

        var menu = new ContextMenuStrip
        {
            BackColor = bg,
            ForeColor = fg,
            ShowImageMargin = false,
            Font = new Font("Microsoft YaHei UI", 9f),
            Padding = new Padding(4, 6, 4, 6),
        };

        ToolStripMenuItem Item(string text, Action act, bool check = false, bool on = false)
        {
            var mi = new ToolStripMenuItem(text)
            {
                ForeColor = fg,
                BackColor = bg,
                Checked = on,
                CheckOnClick = false,
            };
            mi.Click += (_, _) => act();
            return mi;
        }

        menu.Items.Add(Item(_bridge.IsPlaying ? "暂停" : "播放", () => _bridge.TogglePlay()));
        menu.Items.Add(Item("上一首", () => _bridge.PrevTrack()));
        menu.Items.Add(Item("下一首", () => _bridge.NextTrack()));
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add(Item("桌面歌词", () => _bridge.ToggleDesktopLyric(), true, _bridge.HasDesktopLyric));
        menu.Items.Add(Item("显示主界面", () => _bridge.ShowMainWindow()));
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add(Item("窗口置顶", () =>
        {
            TopMost = !TopMost;
            _prefs.Pinned = TopMost;
            _prefs.Save();
        }, true, TopMost));
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add(Item("关闭迷你条", Hide));
        menu.Items.Add(Item("退出梦之音乐", () => _bridge.RequestExit()));

        menu.Closed += (_, _) =>
        {
            _menuOpen = false;
            _key = "";
            var m = menu;
            BeginInvoke(new Action(() => m.Dispose()));
        };

        _menuOpen = true;
        menu.Show(Cursor.Position);
    }

    // ---------------- 绘制 ----------------

    private void Redraw()
    {
        if (!IsHandleCreated || IsDisposed) return;
        EnsureFonts();
        EnsureSurface();

        var g = _g;
        if (g == null || _bmp == null) return;

        var W = Width;
        var H = Height;
        var s = _s;

        var fade = _fade / 100f;
        var shown = fade > 0.02f;

        g.Clear(Color.Transparent);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        g.TextRenderingHint = TextRenderingHint.AntiAlias;

        // 1) 悬停浮出的玻璃底（平时全透明，只有封面歌名按键）
        if (shown)
        {
            using var path = Round(new RectangleF(0.5f, 0.5f, W - 1f, H - 1f), 14 * s);
            using (var b = new SolidBrush(Color.FromArgb((int)(206 * fade), 17, 18, 24)))
                g.FillPath(b, path);
            using var pen = new Pen(Color.FromArgb((int)(42 * fade), 255, 255, 255), Math.Max(1f, 1f * s));
            g.DrawPath(pen, path);
        }

        // 2) 封面
        var cov = 32 * s;
        var padL = 10 * s;
        var coverRect = new RectangleF(padL, (H - cov) / 2f, cov, cov);

        using (var path = Round(coverRect, 9 * s))
        {
            if (_cover != null)
            {
                var st = g.Save();
                g.SetClip(path);
                g.DrawImage(_cover, coverRect);
                g.Restore(st);
            }
            else
            {
                using var lg = new LinearGradientBrush(coverRect,
                    Color.FromArgb(150, 124, 92, 255), Color.FromArgb(150, 56, 160, 255), 45f);
                g.FillPath(lg, path);
                if (_fWord != null)
                {
                    using var wb = new SolidBrush(Color.FromArgb(225, 255, 255, 255));
                    var sz = g.MeasureString("♪", _fWord);
                    g.DrawString("♪", _fWord, wb,
                        coverRect.X + (coverRect.Width - sz.Width) / 2f,
                        coverRect.Y + (coverRect.Height - sz.Height) / 2f);
                }
            }

            using var edge = new Pen(Color.FromArgb(66, 255, 255, 255), Math.Max(1f, 1f * s));
            g.DrawPath(edge, path);
        }

        // 3) 按键布局
        _hits.Clear();
        var btn = 26 * s;
        var gapB = 3 * s;
        var rightMargin = 9 * s;
        var ry = (H - btn) / 2f;

        // 收缩态右端就是「下一首」；悬停时窗口往右长，附加三键排在它后面展开
        var exW = 20 * s;
        var exGap = 2 * s;
        var exTotal = exW * 3 + exGap * 2;
        var tone = Math.Clamp((fade - 0.1f) / 0.6f, 0f, 1f);
        var exShown = exTotal * tone;

        var clusterRight = W - rightMargin - exShown;
        var rNext = new RectangleF(clusterRight - btn, ry, btn, btn);
        var rPlay = new RectangleF(rNext.X - gapB - btn, ry, btn, btn);
        var rPrev = new RectangleF(rPlay.X - gapB - btn, ry, btn, btn);

        var rLyric = new RectangleF(clusterRight + 12 * s, (H - exW) / 2f, exW, exW);
        var rOpen = new RectangleF(rLyric.Right + exGap, (H - exW) / 2f, exW, exW);
        var rClose = new RectangleF(rOpen.Right + exGap, (H - exW) / 2f, exW, exW);

        // 4) 文本区：宽度只由内容决定，展开时文字不跟着缩
        var titleX = coverRect.Right + 10 * s;
        var titleRight = rPrev.X - 8 * s;
        var boxW = Math.Max(24 * s, titleRight - titleX);

        var title = _bridge.NowTitle;
        if (string.IsNullOrWhiteSpace(title)) title = "梦之音乐";

        if (title != _lastTitle)
        {
            _lastTitle = title;
            _marquee = 0;
            _marqueeDir = 1;
        }

        var font = _fTitle!;
        var tw = g.MeasureString(title, font).Width;
        _overflow = Math.Max(0f, tw - boxW);
        var scroll = _overflow > 0.5f && fade > 0.5f;

        var lineH = g.MeasureString("国Ag", font).Height;
        var ty = (H - lineH) / 2f - (shown ? 5.5f * s : 0f);

        using (var fmt = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            Alignment = StringAlignment.Near,
            LineAlignment = StringAlignment.Center,
            FormatFlags = StringFormatFlags.NoWrap,
        })
        {
            var st = g.Save();
            g.SetClip(new RectangleF(titleX - 1, 0, boxW + 2, H));

            if (scroll)
            {
                var tx = titleX - _marquee;
                using (var sh = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
                    g.DrawString(title, font, sh, tx + 1.2f * s, ty + 1.2f * s);
                using var tb = new SolidBrush(Color.FromArgb(250, 255, 255, 255));
                g.DrawString(title, font, tb, tx, ty);
            }
            else
            {
                var tr = new RectangleF(titleX, ty, boxW, lineH);
                using (var sh = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
                    g.DrawString(title, font, sh, new RectangleF(tr.X + 1.2f * s, tr.Y + 1.2f * s, tr.Width, tr.Height), fmt);
                using var tb = new SolidBrush(Color.FromArgb(250, 255, 255, 255));
                g.DrawString(title, font, tb, tr, fmt);
            }

            g.Restore(st);
        }

        if (shown && _fArtist != null)
        {
            var artist = _bridge.NowArtist;
            if (!string.IsNullOrWhiteSpace(artist))
            {
                var aAlpha = (int)(190 * Math.Max(0f, (fade - 0.15f) / 0.85f));
                using var fmt2 = new StringFormat(StringFormatFlags.NoWrap)
                {
                    Trimming = StringTrimming.EllipsisCharacter,
                    Alignment = StringAlignment.Near,
                    LineAlignment = StringAlignment.Center,
                };
                using var ab = new SolidBrush(Color.FromArgb(aAlpha, 214, 216, 228));
                var ah = g.MeasureString("国Ag", _fArtist).Height;
                g.DrawString(artist, _fArtist, ab,
                    new RectangleF(titleX, H / 2f + 1.5f * s, boxW, ah), fmt2);
            }
        }

        // 5) 三键常驻 + 悬停才露的三键
        DrawButton(g, rPrev, BtnPrev, fade, false);
        DrawButton(g, rPlay, BtnPlay, fade, false);
        DrawButton(g, rNext, BtnNext, fade, false);

        if (fade > 0.3f)
        {
            DrawButton(g, rLyric, BtnLyric, fade, true);
            DrawButton(g, rOpen, BtnOpen, fade, true);
            DrawButton(g, rClose, BtnClose, fade, true);
        }

        // 6) 七彩进度线（悬停才出）
        if (shown)
        {
            var dur = _bridge.DurationMs;
            var ratio = dur > 0 ? Math.Clamp(_bridge.PositionMs / (double)dur, 0d, 1d) : 0d;
            var lineRect = new RectangleF(12 * s, H - 4.4f * s, W - 24 * s, 2.2f * s);

            using (var bgB = new SolidBrush(Color.FromArgb((int)(48 * fade), 255, 255, 255)))
                g.FillRectangle(bgB, lineRect);

            if (ratio > 0.001)
            {
                var fill = new RectangleF(lineRect.X, lineRect.Y, (float)(lineRect.Width * ratio), lineRect.Height);
                using var lg = new LinearGradientBrush(lineRect, Color.Black, Color.Black, 0f);
                lg.InterpolationColors = new ColorBlend { Colors = Rainbow, Positions = RainbowPos };

                var st = g.Save();
                g.SetClip(fill);
                g.FillRectangle(lg, lineRect);
                g.Restore(st);

                using var kb = new SolidBrush(Color.FromArgb((int)(255 * fade), 255, 255, 255));
                var kd = 4.6f * s;
                g.FillEllipse(kb, fill.Right - kd / 2f, lineRect.Y + lineRect.Height / 2f - kd / 2f, kd, kd);
            }
        }

        Push();
    }

    private void DrawButton(Graphics g, RectangleF r, int id, float fade, bool extra)
    {
        var alphaIn = extra ? Math.Max(0f, (fade - 0.3f) / 0.7f) : 1f;
        if (alphaIn <= 0.01f) return;

        var hot = _hot == id;
        var pressed = _pressed == id;

        if (hot || pressed)
        {
            using var path = Round(r, 8 * _s);
            using var b = new SolidBrush(Color.FromArgb((int)((pressed ? 52 : 34) * alphaIn), 255, 255, 255));
            g.FillPath(b, path);
        }

        var alpha = (int)((hot ? 252 : 196) * alphaIn);
        if (pressed) alpha = 255;

        var accent = id == BtnLyric && _bridge.HasDesktopLyric
            ? Color.FromArgb(alpha, 150, 190, 255)
            : Color.FromArgb(alpha, 246, 246, 250);

        DrawGlyph(g, id, r, accent, alpha);

        if (!extra || fade > 0.55f) _hits.Add((r, id));
    }

    private void DrawGlyph(Graphics g, int id, RectangleF r, Color color, int alpha)
    {
        var s = _s;
        var cx = r.X + r.Width / 2f;
        var cy = r.Y + r.Height / 2f;
        var u = r.Width / 2f;

        using var brush = new SolidBrush(color);
        using var pen = new Pen(color, Math.Max(1.3f, 1.6f * s))
        {
            StartCap = LineCap.Round,
            EndCap = LineCap.Round,
            LineJoin = LineJoin.Round,
        };

        switch (id)
        {
            case BtnPlay:
                if (_bridge.IsPlaying)
                {
                    var bw = 2.2f * s;
                    var h = u * 0.86f;
                    var gap = 2.4f * s;
                    g.FillRectangle(brush, cx - gap - bw / 2f, cy - h / 2f, bw, h);
                    g.FillRectangle(brush, cx + gap - bw / 2f, cy - h / 2f, bw, h);
                }
                else
                {
                    var h = u * 0.92f;
                    g.FillPolygon(brush,
                    [
                        new PointF(cx - u * 0.30f, cy - h / 2f),
                        new PointF(cx + u * 0.44f, cy),
                        new PointF(cx - u * 0.30f, cy + h / 2f),
                    ]);
                }
                break;

            case BtnPrev:
            case BtnNext:
            {
                var sgn = id == BtnPrev ? -1f : 1f;
                var w = 5.0f * s;
                var h = 8.6f * s;
                var barW = 1.8f * s;
                g.FillPolygon(brush,
                [
                    new PointF(cx - sgn * w * 0.85f, cy - h / 2f),
                    new PointF(cx + sgn * w * 0.45f, cy),
                    new PointF(cx - sgn * w * 0.85f, cy + h / 2f),
                ]);
                var bx = cx + sgn * (w * 0.45f + barW * 1.5f);
                g.FillRectangle(brush, bx - barW / 2f, cy - h / 2f, barW, h);
                break;
            }

            case BtnClose:
            {
                var d = 4.6f * s;
                g.DrawLine(pen, cx - d, cy - d, cx + d, cy + d);
                g.DrawLine(pen, cx + d, cy - d, cx - d, cy + d);
                break;
            }

            case BtnOpen:
            {
                var d = 4.0f * s;
                g.DrawLine(pen, cx - d, cy + d, cx + d, cy - d);
                g.DrawLine(pen, cx + d, cy - d, cx - d, cy - d);
                g.DrawLine(pen, cx + d, cy - d, cx + d, cy + d);
                break;
            }

            case BtnLyric:
                if (_fWord != null)
                {
                    using var wb = new SolidBrush(color);
                    using var fmt = new StringFormat
                    {
                        Alignment = StringAlignment.Center,
                        LineAlignment = StringAlignment.Center,
                    };
                    g.DrawString("词", _fWord, wb, new RectangleF(r.X, r.Y, r.Width, r.Height), fmt);
                }
                break;
        }
    }

    private static GraphicsPath Round(RectangleF r, float radius)
    {
        var p = new GraphicsPath();
        var d = Math.Min(radius * 2f, Math.Min(r.Width, r.Height));
        p.AddArc(r.X, r.Y, d, d, 180, 90);
        p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }

    // ---------------- 分层窗口 ----------------

    private void EnsureSurface()
    {
        if (_memDc != IntPtr.Zero && _dibW == Width && _dibH == Height) return;

        // 顺带把封面换成当前曲目的（封面只在这里解一次，不跟着每帧重解）
        SyncCover();

        ReleaseSurface();

        var w = Math.Max(1, Width);
        var h = Math.Max(1, Height);

        var bmi = new BITMAPINFO { bmiColors = new int[3] };
        bmi.bmiHeader.biSize = Marshal.SizeOf<BITMAPINFOHEADER>();
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = 0;
        bmi.bmiHeader.biSizeImage = w * h * 4;

        _dib = CreateDIBSection(IntPtr.Zero, ref bmi, 0, out _dibBits, IntPtr.Zero, 0);
        _dibW = w;
        _dibH = h;

        if (_dib == IntPtr.Zero)
        {
            PlayerBridge.Log("MiniWindow: CreateDIBSection 失败 err=" + Marshal.GetLastWin32Error());
            return;
        }

        var screenDc = GetDC(IntPtr.Zero);
        _memDc = CreateCompatibleDC(screenDc);
        ReleaseDC(IntPtr.Zero, screenDc);
        _oldDib = SelectObject(_memDc, _dib);

        // 必须用 32bppPArgb 位图再整块拷进 DIB：
        // Graphics.FromHdc 画到屏幕 DC 会丢掉 alpha，整条会变成不透明黑块。
        _bmp = new Bitmap(w, h, PixelFormat.Format32bppPArgb);
        _g = Graphics.FromImage(_bmp);
        _g.SmoothingMode = SmoothingMode.AntiAlias;
        _g.TextRenderingHint = TextRenderingHint.AntiAlias;
        _g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
    }

    private void SyncCover()
    {
        var bytes = _bridge.NowCover;
        if (ReferenceEquals(bytes, _coverBytes)) return;

        _coverBytes = bytes;
        _cover?.Dispose();
        _cover = null;

        if (bytes is not { Length: > 0 }) return;

        try
        {
            using var ms = new MemoryStream(bytes);
            using var raw = Image.FromStream(ms);
            _cover = new Bitmap(raw, new Size(Math.Max(1, Width), Math.Max(1, Width)));
        }
        catch
        {
            _cover = null;
        }
    }

    private void ReleaseSurface()
    {
        if (_g != null) { _g.Dispose(); _g = null; }
        if (_bmp != null) { _bmp.Dispose(); _bmp = null; }

        if (_memDc != IntPtr.Zero)
        {
            if (_oldDib != IntPtr.Zero) SelectObject(_memDc, _oldDib);
            DeleteDC(_memDc);
            _memDc = IntPtr.Zero;
            _oldDib = IntPtr.Zero;
        }

        if (_dib != IntPtr.Zero)
        {
            DeleteObject(_dib);
            _dib = IntPtr.Zero;
            _dibBits = IntPtr.Zero;
        }
    }

    private void Push()
    {
        if (_memDc == IntPtr.Zero || _dib == IntPtr.Zero || _bmp == null || !IsHandleCreated) return;

        var rect = new Rectangle(0, 0, _bmp.Width, _bmp.Height);
        var data = _bmp.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format32bppPArgb);
        try
        {
            var stride = data.Stride;
            if (stride == _bmp.Width * 4)
            {
                CopyMemory(_dibBits, data.Scan0, (IntPtr)((long)stride * _bmp.Height));
            }
            else
            {
                for (var row = 0; row < _bmp.Height; row++)
                {
                    var src = IntPtr.Add(data.Scan0, row * stride);
                    var dst = IntPtr.Add(_dibBits, row * _bmp.Width * 4);
                    CopyMemory(dst, src, (IntPtr)(_bmp.Width * 4));
                }
            }
        }
        finally
        {
            _bmp.UnlockBits(data);
        }

        PushAt(Location);
    }

    private void PushAt(Point location)
    {
        var screenDc = GetDC(IntPtr.Zero);
        try
        {
            var size = new SIZE(Width, Height);
            var src = new POINT(0, 0);
            var dst = new POINT(location.X, location.Y);

            // 这个矩形就是像素真正贴到屏幕的位置，命中判断只信它
            _screenRect = new Rectangle(dst.X, dst.Y, size.CX, size.CY);

            var blend = new BLENDFUNCTION { BlendOp = 0, BlendFlags = 0, SourceConstantAlpha = 255, AlphaFormat = 1 };
            if (!UpdateLayeredWindow(Handle, screenDc, ref dst, ref size, _memDc, ref src, 0, ref blend, ULW_ALPHA))
                PlayerBridge.Log($"MiniWindow: UpdateLayeredWindow 失败 err={Marshal.GetLastWin32Error()}");
        }
        finally
        {
            ReleaseDC(IntPtr.Zero, screenDc);
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _tick.Stop();
            _tick.Dispose();
            ReleaseSurface();
            _measure?.Dispose();
            _measureBmp?.Dispose();
            _cover?.Dispose();
            _cover = null;
            _fTitle?.Dispose();
            _fArtist?.Dispose();
            _fWord?.Dispose();

            try { _prefs.Left = Left; _prefs.Top = Top; _prefs.Save(); } catch { }
        }
        base.Dispose(disposing);
    }

    // ---------------- P/Invoke ----------------

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT(int x, int y)
    {
        public int X = x;
        public int Y = y;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SIZE(int cx, int cy)
    {
        public int CX = cx;
        public int CY = cy;
    }

    [StructLayout(LayoutKind.Sequential, Pack = 1)]
    private struct BLENDFUNCTION
    {
        public byte BlendOp;
        public byte BlendFlags;
        public byte SourceConstantAlpha;
        public byte AlphaFormat;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BITMAPINFOHEADER
    {
        public int biSize;
        public int biWidth;
        public int biHeight;
        public short biPlanes;
        public short biBitCount;
        public int biCompression;
        public int biSizeImage;
        public int biXPelsPerMeter;
        public int biYPelsPerMeter;
        public int biClrUsed;
        public int biClrImportant;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BITMAPINFO
    {
        public BITMAPINFOHEADER bmiHeader;
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 3)]
        public int[] bmiColors;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    private struct APPBARDATA
    {
        public int cbSize;
        public IntPtr hWnd;
        public uint uCallbackMessage;
        public uint uEdge;
        public RECT rc;
        public IntPtr lParam;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr SHAppBarMessage(int dwMessage, ref APPBARDATA pData);

    [DllImport("user32.dll")] private static extern IntPtr GetDC(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern int ReleaseDC(IntPtr hWnd, IntPtr hDc);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UpdateLayeredWindow(IntPtr hWnd, IntPtr hdcDst,
        ref POINT pptDst, ref SIZE psize, IntPtr hdcSrc, ref POINT pptSrc,
        int crKey, ref BLENDFUNCTION pblend, int dwFlags);

    [DllImport("gdi32.dll")] private static extern IntPtr CreateCompatibleDC(IntPtr hDc);
    [DllImport("gdi32.dll")] private static extern bool DeleteDC(IntPtr hDc);
    [DllImport("gdi32.dll")] private static extern IntPtr SelectObject(IntPtr hDc, IntPtr hObj);
    [DllImport("gdi32.dll")] private static extern bool DeleteObject(IntPtr hObj);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateDIBSection(IntPtr hDc, ref BITMAPINFO pbmi, int usage,
        out IntPtr ppvBits, IntPtr hSection, int offset);

    [DllImport("kernel32.dll", EntryPoint = "RtlMoveMemory")]
    private static extern void CopyMemory(IntPtr dest, IntPtr src, IntPtr count);
}

/// <summary>迷你条的位置与置顶，存 %APPDATA%\DreamMusic\mini-bar.json。</summary>
internal sealed class MiniPrefs
{
    public int Left { get; set; } = -1;
    public int Top { get; set; } = -1;
    public bool Pinned { get; set; } = true;

    private static string FilePath => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "DreamMusic", "mini-bar.json");

    private static readonly JsonSerializerOptions JsonOpts = new() { WriteIndented = true };

    public static MiniPrefs Load()
    {
        try
        {
            if (!File.Exists(FilePath)) return new MiniPrefs();
            var json = File.ReadAllText(FilePath);
            return JsonSerializer.Deserialize<MiniPrefs>(json, JsonOpts) ?? new MiniPrefs();
        }
        catch
        {
            return new MiniPrefs();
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
            // 存不了就算，不能因为记位置失败影响播放
        }
    }
}
