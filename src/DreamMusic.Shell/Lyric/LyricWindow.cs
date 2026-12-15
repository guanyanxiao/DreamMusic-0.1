using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Linq;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace DreamMusic.Shell;

/// <summary>
/// 桌面歌词条（对标第三方 PC 播放器的同款行为）：
///   · 贴顶窄条，可拖，位置记忆
///   · 悬停浮出控制条，移开自动收起
///   · 锁定后整窗穿透，解锁时只有条体可点可拖，其余区域照样穿透
///   · 单行 / 双行，已播 / 当前 / 未播三色分设
///   · 字号、字体、粗斜体、整体透明度可调
///   · 竖排是中式混排：汉字数字中文标点正立逐字向下，连续英文侧倒横嵌，绝不整框旋转
/// 全部分层窗口自绘（UpdateLayeredWindow），所以是真正的逐像素半透明。
/// </summary>
public sealed class LyricWindow : Form
{
    private const int WS_EX_LAYERED = 0x00080000;
    private const int WS_EX_TRANSPARENT = 0x00000020;
    private const int WS_EX_TOOLWINDOW = 0x00000080;
    private const int WS_EX_NOACTIVATE = 0x08000000;
    private const int WM_NCHITTEST = 0x0084;
    private const int HTTRANSPARENT = -1;
    private const int HTCLIENT = 1;

    private const int BarH = 46;
    private const int BtnSize = 32;
    private const int BtnGap = 7;

    private readonly PlayerBridge _bridge;
    private LyricStyle _style = new();

    private readonly System.Windows.Forms.Timer _timer = new() { Interval = 70 };
    private readonly System.Windows.Forms.Timer _hoverTimer = new() { Interval = 160 };

    private Bitmap? _bmp;
    private Graphics? _g;

    private RectangleF _bodyRect;
    private RectangleF _barRect;

    private bool _barVisible;
    private int _barFade;          // 0 = 全透明，100 = 完全显示

    // 锁定态不用控制条，只在右上角留一枚可点的小锁：划过歌词它就浮出来，点一下解锁
    private bool _badgeVisible;
    private int _badgeFade;
    private bool _badgeHot;
    private int _hotBtn = -1;

    private bool _dragging;
    private Point _dragStart;
    private Point _dragOrigin;

    private int _lastIdx = int.MinValue;
    private int _lastSung = -1;      // 当前句已经唱到第几个字（字级时间戳），-1 = 本句不逐字
    private long _lastInsideAt;
    private Rectangle _screenRect;   // 像素实际贴在屏幕上的矩形（ULW 的 dst+size）
    private string _lastKey = "";
    private bool _forceRedraw = true;
    private bool _closing;

    public LyricStyle Style => _style;

    public LyricWindow(PlayerBridge bridge, LyricStyle style)
    {
        _bridge = bridge;
        _style = style;

        FormBorderStyle = FormBorderStyle.None;
        ShowInTaskbar = false;
        TopMost = true;
        StartPosition = FormStartPosition.Manual;
        DoubleBuffered = true;
        BackColor = Color.Black;
        Text = "梦之音乐 · 桌面歌词";

        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint |
                 ControlStyles.OptimizedDoubleBuffer, true);

        Relayout();

        _timer.Tick += (_, _) => Tick();
        _hoverTimer.Tick += (_, _) =>
        {
            _hoverTimer.Stop();
            if (!_style.BarAutoHide) return;
            _barVisible = false;
        };

        MouseEnter += (_, _) => WakeBar();
        MouseMove += OnMouseMove;
        MouseDown += OnMouseDown;
        MouseUp += OnMouseUp;
        MouseDoubleClick += (_, _) => { if (!_style.Locked) OpenSettings(); };
        MouseWheel += (_, e) => { _bridge.ChangeVolume(e.Delta > 0 ? 4 : -4); };
    }

    protected override CreateParams CreateParams
    {
        get
        {
            var cp = base.CreateParams;
            cp.ExStyle |= WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            // 这里绝对不能加 WS_EX_TRANSPARENT：锁定状态是会被持久化的，
            // 一旦写进 ExStyle，下次开桌面歌词整个窗口连解锁热区都收不到鼠标，
            // 用户就彻底锁死了。锁定只靠 WM_NCHITTEST 逐点放行，别在样式上动刀。
            return cp;
        }
    }

    // ---------------- 尺寸与位置 ----------------

    /// <summary>根据字体/行数/横竖排算窗口大小；没有记忆位置就贴顶居中。</summary>
    public void Relayout()
    {
        var wa = Screen.PrimaryScreen?.WorkingArea ?? new Rectangle(0, 0, 1600, 1000);
        var scale = DeviceDpi / 96f;
        var fs = _style.FontSize * scale;

        int w, h;
        if (_style.Vertical)
        {
            h = (int)Math.Round(wa.Height * 0.62);
            w = (int)Math.Round(fs * (_style.LineCount == 2 ? 4.6 : 2.6) + 28);
        }
        else
        {
            w = (int)Math.Round(wa.Width * Math.Clamp(_style.WidthRatio, 0.28, 0.98));
            var bodyH = BodyHeight(fs);
            h = (int)Math.Round(bodyH) + BarH;
        }

        // 记住的位置可能落在已拔掉的显示器上，兜回主屏
        var x = _style.Left;
        var y = _style.Top;
        var auto = x < 0 || y < 0 || !IsOnAnyScreen(x, y);

        if (auto)
        {
            x = _style.Vertical
                ? wa.Right - w - (int)(24 * scale)
                : wa.Left + (wa.Width - w) / 2;
            y = _style.Vertical
                ? wa.Top + (wa.Height - h) / 2
                : wa.Top + (int)(2 * scale);
        }

        // 无论记忆位置还是自动位置，都不许把条拖出屏幕（否则用户就"弄丢"了）
        x = Math.Clamp(x, wa.Left, Math.Max(wa.Left, wa.Right - w));
        y = Math.Clamp(y, wa.Top, Math.Max(wa.Top, wa.Bottom - h));

        SetBounds(x, y, Math.Max(120, w), Math.Max(60, h));
        _bodyRect = new RectangleF(0, 0, Width, Height - BarH);
        _barRect = new RectangleF(0, Height - BarH, Width, BarH);
        _forceRedraw = true;
    }

    private static bool IsOnAnyScreen(int x, int y)
    {
        foreach (var s in Screen.AllScreens)
            if (s.WorkingArea.Contains(new Point(x, y))) return true;
        return false;
    }

    private float BodyHeight(float fs)
    {
        if (_style.Vertical) return Height - BarH;
        if (_style.LineCount <= 1) return fs * 1.62f + fs * 0.36f;
        return fs * 1.30f + fs * 0.92f + fs * 0.42f;
    }

    // ---------------- 样式 ----------------

    public void ApplyStyle(LyricStyle style, bool save)
    {
        _style = style;
        if (save) _style.Save();

        // 锁定时不再用 WS_EX_TRANSPARENT 整窗禁用鼠标（那样连解锁热区都点不到），
        // 改成 WM_NCHITTEST 里逐点判断，效果一样但留得住一个解锁口子。
        Relayout();
        _lastIdx = int.MinValue;
        _forceRedraw = true;
        _lastInsideAt = Environment.TickCount64;
        _badgeVisible = false;
        _badgeFade = 0;
        _badgeHot = false;
        Redraw();
    }

    // ---------------- 计时 ----------------

    public void StartTracking()
    {
        _forceRedraw = true;
        if (!_timer.Enabled) _timer.Start();
        Redraw();
    }

    public void StopTracking() => _timer.Stop();

    private void Tick()
    {
        var idx = CurrentIndex();
        var key = NowKey() + "|" + _style.LineCount + "|" + _style.TwoLineLayout;

        var need = false;

        // 锁定时整窗只有右上角那枚小锁可点，正文照旧穿透。
        // 鼠标划过歌词 → 小锁浮出；移开 1.3 秒后自己收回去。
        // 坐标基准是 _screenRect —— 就是 UpdateLayeredWindow 把像素贴上去的那块矩形，
        // PointToClient 与 GetWindowRect 在这个分层窗口上都实测偏移过，谁都别用。
        if (_style.Locked && IsHandleCreated)
        {
            var now = Environment.TickCount64;
            var cursor = Cursor.Position;
            var inside = _screenRect.Width > 0 && _screenRect.Contains(cursor);
            var hot = BadgeScreenRect.Contains(cursor);

            if (inside) _lastInsideAt = now;

            // 锁定态永远不弹整条控制条，那是没锁时用的
            _barVisible = false;

            if (inside) _badgeVisible = true;
            else if (_badgeVisible && _style.BarAutoHide && now - _lastInsideAt > 1300) _badgeVisible = false;

            if (hot != _badgeHot) { _badgeHot = hot; need = true; }
        }

        if (idx != _lastIdx || key != _lastKey)
        {
            _lastIdx = idx;
            _lastKey = key;
            need = true;
        }

        // 逐字高亮每唱过一个字都要重画，但只有真字级戳的句子才有这一步
        var sung = _style.WordHighlight ? SungChars(CurLine(), LyricMs) : -1;
        if (sung != _lastSung) { _lastSung = sung; need = true; }

        // 控制条淡入淡出（不靠 _dirty，避免一帧就没）
        var target = _barVisible ? 100 : 0;
        if (_barFade != target)
        {
            var step = target > _barFade ? 40 : 22;
            _barFade = target > _barFade
                ? Math.Min(target, _barFade + step)
                : Math.Max(target, _barFade - step);
            need = true;
        }

        // 小锁同样淡入淡出，悬停时更亮
        var bTarget = _badgeVisible ? 100 : 0;
        if (_badgeFade != bTarget)
        {
            var step = bTarget > _badgeFade ? 50 : 30;
            _badgeFade = Math.Max(0, Math.Min(bTarget, _badgeFade + (_badgeFade < bTarget ? step : -step)));
            need = true;
        }

        if (_forceRedraw) { _forceRedraw = false; need = true; }

        if (need) Redraw();
    }

    private string NowKey()
    {
        var lines = _bridge.Lyrics;
        if (lines.Count == 0) return "empty";
        return lines.Count + "|" + lines[0].Text;
    }

    private int CurrentIndex()
    {
        var lines = _bridge.Lyrics;
        if (lines.Count == 0) return -1;
        var ms = LyricMs;
        var idx = -1;
        for (var i = 0; i < lines.Count; i++)
        {
            if (lines[i].TimeMs <= ms) idx = i;
            else break;
        }
        return idx;
    }

    /// <summary>歌词时间轴用的播放位置：提前量和前端保持同一个 60ms，两边不一致的话桌面歌词和主界面会差一拍。</summary>
    private int LyricMs => _bridge.PositionMs + 60 + _bridge.LyricOffsetMs;

    private LrcLine? CurLine()
    {
        var lines = _bridge.Lyrics;
        if (lines.Count == 0) return null;
        var idx = CurrentIndex();
        return lines[Math.Clamp(idx < 0 ? 0 : idx, 0, lines.Count - 1)];
    }

    /// <summary>这一句唱到 ms 时已经点亮几个字；没有真实字级时间戳返回 -1，那种句子只能整句亮。</summary>
    private static int SungChars(LrcLine? line, int ms)
    {
        var words = line?.Words;
        if (words == null) return -1;
        var n = 0;
        foreach (var w in words)
        {
            if (w.TimeMs > ms) break;
            n += w.Text.Length;
        }
        return Math.Min(n, line!.Text.Length);
    }

    // ---------------- 绘制 ----------------

    private Font MkFont(float px, bool primary)
    {
        var st = FontStyle.Regular;
        if (_style.Bold) st |= FontStyle.Bold;
        if (_style.Italic) st |= FontStyle.Italic;
        if (!primary) { /* 次要行同样字型，只改字号 */ }
        try
        {
            return new Font(_style.FontFamily, px, st, GraphicsUnit.Pixel);
        }
        catch
        {
            return new Font("Microsoft YaHei UI", px, st, GraphicsUnit.Pixel);
        }
    }

    public void Redraw()
    {
        if (!IsHandleCreated || _closing) return;

        if (_logBudget-- > 0)
            PlayerBridge.Log($"redraw w={Width} h={Height} at {Left},{Top} dpi={DeviceDpi}");

        EnsureSurface();
        if (_g == null) return;

        var g = _g;
        g.Clear(Color.Transparent);

        var scale = DeviceDpi / 96f;
        var fs = _style.FontSize * scale;
        var alpha = (int)Math.Round(255 * Math.Clamp(_style.Opacity, 0.05, 1.0));

        // 条体
        if (_style.ShowBackdrop)
        {
            var radius = _style.Vertical ? 22f : Math.Min(_bodyRect.Height / 2f, 26f);
            using var path = Rounded(_bodyRect, radius);
            using var fill = new SolidBrush(Color.FromArgb((int)(alpha * 0.90), 6, 7, 11));
            g.FillPath(fill, path);

            using var edge = new Pen(Color.FromArgb(38, 255, 255, 255), 1f);
            g.DrawPath(edge, path);

            // 顶部一道很淡的高光，让胶囊不像一块死黑
            using var gloss = new LinearGradientBrush(
                new RectangleF(0, 0, Width, _bodyRect.Height),
                Color.FromArgb((int)(alpha * 0.10), 255, 255, 255),
                Color.FromArgb(0, 255, 255, 255), 90f);
            using var glossPath = Rounded(_bodyRect, radius);
            g.FillPath(gloss, glossPath);
        }

        DrawLyric(g, fs, alpha);
        DrawBar(g, alpha);
        if (_style.Locked) DrawLockHint(g);
        g.Flush(FlushIntention.Sync);

        if (Environment.GetEnvironmentVariable("DM_DUMP") == "1")
        {
            try { _bmp?.Save(Path.Combine(Path.GetTempPath(), "dm-lyric-bmp.png"), ImageFormat.Png); } catch { }
        }

        Push();
    }

    private int _logBudget = 12;

    private IntPtr _dib = IntPtr.Zero;
    private IntPtr _dibBits = IntPtr.Zero;
    private IntPtr _memDc = IntPtr.Zero;
    private IntPtr _oldDib = IntPtr.Zero;
    private int _dibW, _dibH;

    [StructLayout(LayoutKind.Sequential)]
    private struct BITMAPINFOHEADER
    {
        public int biSize, biWidth, biHeight;
        public short biPlanes, biBitCount;
        public int biCompression, biSizeImage;
        public int biXPelsPerMeter, biYPelsPerMeter;
        public int biClrUsed, biClrImportant;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BITMAPINFO
    {
        public BITMAPINFOHEADER bmiHeader;
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 3)]
        public int[] bmiColors;
    }

    [DllImport("kernel32.dll", EntryPoint = "RtlMoveMemory")]
    private static extern void CopyMemory(IntPtr dest, IntPtr src, IntPtr count);

    [DllImport("gdi32.dll")]
    private static extern IntPtr CreateDIBSection(IntPtr hdc, ref BITMAPINFO pbmi,
        uint usage, out IntPtr ppvBits, IntPtr hSection, uint offset);

    private void DrawLyric(Graphics g, float fs, int alpha)
    {
        var lines = _bridge.Lyrics;
        var idx = CurrentIndex();

        if (lines.Count == 0)
        {
            var txt = _bridge.NowTitle.Length > 0
                ? "♪ " + _bridge.NowTitle + "　·　暂无歌词"
                : "♪ 梦之音乐　·　暂无歌词";

            // 竖排窗口只有 235 宽，横着塞一行字会被压成一团，得让它竖着走；
            // 而且竖起来更费地方，只放歌名，不挂「暂无歌词」那四个字
            if (_style.Vertical)
            {
                var vt = _bridge.NowTitle.Length > 0 ? "♪ " + _bridge.NowTitle : "♪ 梦之音乐";
                var placeholder = new LrcLine { Text = vt };
                var vtColor = Color.FromArgb((int)(alpha * 0.72), 255, 255, 255);
                DrawVertical(g, fs, placeholder, vtColor, -1, vtColor);
                return;
            }

            using var f0 = MkFont(Math.Max(12f, fs * 0.62f), false);
            DrawOutlined(g, txt, f0, Color.FromArgb((int)(alpha * 0.6), 255, 255, 255), _bodyRect, fs);
            return;
        }

        var cur = idx < 0 ? 0 : idx;
        var showSecond = _style.LineCount >= 2;
        var secondIdx = _style.TwoLineLayout == "prev" ? cur - 1 : cur + 1;

        var curLine = lines[Math.Clamp(cur, 0, lines.Count - 1)];
        var curColor = idx < 0
            ? Color.FromArgb((int)(alpha * 0.72), _style.FutureColor)
            : Color.FromArgb(alpha, _style.CurrentColor);

        // 本句有真字级时间戳才逐字着色，没有就整句一个颜色（绝不拿平均值假扫）
        var sung = idx < 0 ? -1 : SungChars(curLine, LyricMs);
        // 逐字的两截各有自己的颜色，默认跟当前句色/未播色一样，所以不改设置看不出差别。
        // 注意不能直接 FromArgb(alpha, c)：那个重载会顶掉颜色自带的 alpha。
        var sungColor = Color.FromArgb((int)(alpha * (_style.WordSungColor.A / 255.0)), _style.WordSungColor);
        var unsungColor = Color.FromArgb((int)(alpha * (_style.WordUnsungColor.A / 255.0)), _style.WordUnsungColor);

        if (_style.Vertical)
        {
            DrawVertical(g, fs, curLine, sung >= 0 ? sungColor : curColor, sung, unsungColor);
            return;
        }

        using var fMain = MkFont(fs, true);
        using var fSub = MkFont(fs * 0.74f, false);

        var padX = fs * 0.9f;
        var innerW = _bodyRect.Width - padX * 2;

        if (!showSecond || secondIdx < 0 || secondIdx >= lines.Count)
        {
            var r = new RectangleF(padX, 0, innerW, _bodyRect.Height);
            DrawSplit(g, curLine.Text, fMain, curColor, sungColor, unsungColor, r, fs, sung);
            return;
        }

        var sub = lines[secondIdx];
        var subColor = _style.TwoLineLayout == "prev"
            ? Color.FromArgb((int)(alpha * 0.62), _style.PastColor)
            : Color.FromArgb((int)(alpha * 0.74), _style.FutureColor);

        var up = fs * 0.21f;
        var rMain = new RectangleF(padX, up, innerW, fs * 1.30f);
        var rSub = new RectangleF(padX, up + fs * 1.30f + fs * 0.06f, innerW, fs * 0.92f);

        DrawSplit(g, curLine.Text, fMain, curColor, sungColor, unsungColor, rMain, fs, sung);
        DrawOutlined(g, sub.Text, fSub, subColor, rSub, fs * 0.74f);
    }

    /// <summary>当前句按字级时间戳分两截上色；sung &lt; 0 表示本句没有字级戳，整句用 lineColor。</summary>
    private void DrawSplit(Graphics g, string text, Font font, Color lineColor, Color sungColor,
        Color unsungColor, RectangleF rect, float fs, int sung)
    {
        if (sung < 0)
        {
            // 没有字级戳：整句一个颜色，跟逐字上线之前完全一样
            DrawOutlined(g, text, font, lineColor, rect, fs);
            return;
        }

        if (sung >= text.Length)
        {
            DrawOutlined(g, text, font, sungColor, rect, fs);
            return;
        }

        // 两截必须同一个字号，否则整句会被画两次、错位重影
        var fitted = font;
        Font? own = null;
        if (rect.Width > 8)
        {
            var w = g.MeasureString(text, font).Width;
            if (w > rect.Width && w > 0)
            {
                own = MkFont(Math.Max(9f, font.Size * rect.Width / w), true);
                fitted = own;
            }
        }

        try
        {
            DrawOutlinedRaw(g, text, fitted, unsungColor, rect, fs);
            if (sung <= 0) return;

            // 整句先铺满未唱色，再把已唱那截用同一套排版重画一遍、只露出前 sung 个字的宽度
            var full = g.MeasureString(text, fitted).Width;
            var left = rect.X + (rect.Width - full) / 2f;
            var cut = g.MeasureString(text[..sung], fitted).Width;

            var st = g.Save();
            g.SetClip(new RectangleF(left - 2f, rect.Y, Math.Max(0f, cut + 2f), rect.Height));
            DrawOutlinedRaw(g, text, fitted, sungColor, rect, fs);
            g.Restore(st);
        }
        finally
        {
            own?.Dispose();
        }
    }

    /// <summary>竖排：汉字/数字/中文标点逐字正立向下；连续英文整段侧倒 90° 嵌进列里。</summary>
    /// <param name="sung">已经点亮几个字；-1 表示本句没有字级时间戳，整句同色。</param>
    private void DrawVertical(Graphics g, float fs, LrcLine line, Color color, int sung, Color unsungColor)
    {
        // 竖排只排原文这一句。译文如果把两种文字挤在一列里，列会溢出，
        // 视觉上也乱；横排那边显示译文就够了。
        var text = line.Text;
        var seen = 0;   // 已经排到第几个字，用来决定这一格是亮的还是暗的

        using var font = MkFont(fs, true);
        var colW = fs * 1.22f;
        var padTop = fs * 0.55f;
        var y = padTop;

        // 竖排固定一列，居中。双列会把一句话拆成两截，读起来断气。
        const int cols = 1;
        var colIndex = 0;
        var colX = _bodyRect.Width / 2f;

        foreach (var run in SplitRuns(text))
        {
            if (run.Latin)
            {
                var runLen = run.Text.Length;
                // 英文是侧倒横嵌的，它的"长度"吃的是竖向高度。一段英文比整列还高时
                // 先整体缩字号，缩到下限还放不下才截断加省略号 —— 总之不能顶出胶囊。
                // 0.90 是给 DrawString 的 StringFormat 内边距留的余量。
                var avail = _bodyRect.Height - padTop * 2f;
                var font2 = font;
                bool ownFont = false;
                var sz = g.MeasureString(run.Text, font);

                if (avail > 0 && sz.Width > avail * 0.90f)
                {
                    var k = Math.Max(0.34f, avail * 0.90f / sz.Width);
                    font2 = MkFont(fs * k, true);
                    ownFont = true;
                    sz = g.MeasureString(run.Text, font2);
                }

                if (y + sz.Width * 1.10f > _bodyRect.Height - padTop && colIndex + 1 < cols)
                {
                    colIndex++;
                    colX -= colW * 1.9f;
                    y = padTop;
                }

                var limit = _bodyRect.Height - padTop * 0.4f - y;
                if (limit > 0 && sz.Width * 1.10f > limit)
                {
                    var keep = Math.Max(1, (int)(run.Text.Length * limit / (sz.Width * 1.10f)) - 1);
                    if (keep < run.Text.Length)
                    {
                        var cut = run.Text[..keep].TrimEnd() + "…";
                        if (ownFont) { font2.Dispose(); ownFont = false; font2 = font; }
                        sz = g.MeasureString(cut, font2);
                        if (sz.Width * 1.10f > limit)
                        {
                            var k2 = Math.Max(0.34f, limit * 0.92f / sz.Width);
                            font2 = MkFont(fs * k2, true);
                            ownFont = true;
                            sz = g.MeasureString(cut, font2);
                        }
                        run.Text = cut;
                    }
                }

                // 框要比量出来的宽度宽一点，否则 StringFormat 的内边距会把尾巴裁掉
                var drawW = sz.Width * 1.12f + fs * 0.4f;
                var st = g.Save();
                g.TranslateTransform(colX, y);
                g.RotateTransform(90f);
                DrawOutlinedRaw(g, run.Text, font2, Lit(seen, sung) ? color : unsungColor,
                    new RectangleF(0, -colW / 2f, drawW, colW), fs);
                g.Restore(st);
                y += sz.Width + fs * 0.12f;
                seen += runLen;

                if (ownFont) font2.Dispose();
                continue;
            }

            foreach (var ch in run.Text)
            {
                if (ch == ' ') { y += fs * 0.36f; seen++; continue; }
                if (y + fs > _bodyRect.Height - padTop * 0.4f)
                {
                    if (colIndex + 1 < cols) { colIndex++; colX -= colW * 1.9f; y = padTop; }
                    else break; // 列用完了就停，别把字画到胶囊外面
                }
                var cell = new RectangleF(colX - colW / 2f, y, colW, fs * 1.16f);
                DrawOutlined(g, ch.ToString(), font, Lit(seen, sung) ? color : unsungColor, cell, fs, StringAlignment.Center);
                y += fs * 1.16f;
                seen++;
            }
        }
    }

    /// <summary>排到第 index 个字时，这个字该不该已经点亮。</summary>
    private static bool Lit(int index, int sung) => sung < 0 || index < sung;

    private RectangleF ColumnRect(int i) => _bodyRect;

    private sealed class Run
    {
        public string Text = "";
        public bool Latin;
    }

    /// <summary>把一行拆成「中文逐字」和「连续英文整段」两类 run。</summary>
    private static List<Run> SplitRuns(string text)
    {
        var runs = new List<Run>();
        var buf = new System.Text.StringBuilder();
        bool? latin = null;

        void Flush()
        {
            if (buf.Length == 0) return;
            runs.Add(new Run { Text = buf.ToString(), Latin = latin == true });
            buf.Clear();
        }

        for (var i = 0; i < text.Length; i++)
        {
            var ch = text[i];

            // 空格有两种含义：英文单词之间（要保留，整句侧倒成一列），
            // 或者中英分隔（要断开）。看它后面第一个非空格字符跟着谁走。
            if (ch == ' ' || ch == '　' || ch == '\t')
            {
                var j = i + 1;
                while (j < text.Length && (text[j] == ' ' || text[j] == '　' || text[j] == '\t')) j++;
                var nextLatin = j < text.Length && IsLatinChar(text[j]);

                if (latin == true && nextLatin) { buf.Append(' '); i = j - 1; continue; }
                Flush();
                latin = null;
                i = j - 1;
                continue;
            }

            var isLatin = IsLatinChar(ch);

            if (latin == null) { latin = isLatin; buf.Append(ch); continue; }

            if (isLatin == latin) buf.Append(ch);
            else { Flush(); latin = isLatin; buf.Append(ch); }
        }
        Flush();
        return runs;
    }

    private static bool IsLatinChar(char ch) =>
        (ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z') ||
        ch == '\'' || ch == '-' || ch == '’' ||
        // 英文标点跟着英文走，否则 "Row, row" 会被逗号劈成两段
        ch == ',' || ch == '.' || ch == '!' || ch == '?' ||
        ch == ';' || ch == ':' || ch == '"' || ch == '/' ||
        ch == '&' || ch == '+' || ch == '=' || ch == '@' ||
        ch == '#' || ch == '%' || ch == '*';

    private void DrawOutlined(Graphics g, string text, Font font, Color color,
        RectangleF rect, float fs, StringAlignment align = StringAlignment.Center)
    {
        DrawOutlinedRaw(g, text, font, color, rect, fs, align);
    }

    /// <summary>先描边再填色，保证压在亮桌面/壁纸上也能读。</summary>
    private void DrawOutlinedRaw(Graphics g, string text, Font font, Color color,
        RectangleF rect, float fs, StringAlignment align = StringAlignment.Center)
    {
        using var sf = new StringFormat
        {
            Alignment = align,
            LineAlignment = StringAlignment.Center,
            FormatFlags = StringFormatFlags.NoWrap,
            Trimming = StringTrimming.EllipsisCharacter,
        };

        var fitted = font;
        var needDispose = false;

        // 太长的句子自动缩到框里，不裁字
        if (rect.Width > 8)
        {
            var w = g.MeasureString(text, font).Width;
            if (w > rect.Width && w > 0)
            {
                var size = Math.Max(9f, font.Size * rect.Width / w);
                fitted = MkFont(size, true);
                needDispose = true;
            }
        }

        var sw = _style.StrokeWidth;
        if (sw > 0.05f)
        {
            var strokeAlpha = (int)(color.A * (_style.StrokeColor.A / 255.0));
            using var pen = new SolidBrush(Color.FromArgb(strokeAlpha, _style.StrokeColor));
            for (var i = 0; i < 8; i++)
            {
                var a = i * Math.PI / 4;
                var dx = (float)(Math.Cos(a) * sw);
                var dy = (float)(Math.Sin(a) * sw);
                g.DrawString(text, fitted, pen,
                    new RectangleF(rect.X + dx, rect.Y + dy, rect.Width, rect.Height), sf);
            }
        }

        using var brush = new SolidBrush(color);
        g.DrawString(text, fitted, brush, rect, sf);

        if (needDispose) fitted.Dispose();
    }

    // ---------------- 悬停控制条 ----------------

    private static readonly string[] Glyphs =
    [
        "\uE892", // 上一句
        "\uE768", // 播放 / 暂停（按状态换）
        "\uE893", // 下一句
        "\uE72E", // 锁定 / 解锁
        "\uE713", // 设置
        "\uE711", // 关闭
    ];

    private RectangleF BtnRect(int i)
    {
        var total = Glyphs.Length * BtnSize + (Glyphs.Length - 1) * BtnGap;
        var x0 = (Width - total) / 2f;
        return new RectangleF(x0 + i * (BtnSize + BtnGap), _barRect.Y + (BarH - BtnSize) / 2f, BtnSize, BtnSize);
    }

    private void DrawLockHint(Graphics g)
    {
        // 锁定时右上角的小锁：划过歌词浮出来，点它就解锁。
        // 这不是"状态提示"，是唯一入口，所以做成看得见、摸得着的按钮。
        if (_badgeFade <= 0) return;

        var r = LockHintRect;
        var a = _badgeFade / 100f * (_badgeHot ? 1f : 0.86f);
        var cx = r.X + r.Width / 2f;
        var cy = r.Y + r.Height / 2f;

        using (var disc = new SolidBrush(Color.FromArgb((int)(255 * (_badgeHot ? 0.62 : 0.46)), 6, 7, 11)))
            g.FillEllipse(disc, r);

        using (var ring = new Pen(Color.FromArgb((int)(255 * a * 0.55), 255, 255, 255), 1.2f))
            g.DrawEllipse(ring, r);

        var ink = _badgeHot ? _style.CurrentColor : Color.FromArgb(242, 242, 246);
        var bodyW = r.Width * 0.46f;
        var bodyH = r.Height * 0.36f;
        var bodyRect = new RectangleF(cx - bodyW / 2f, cy - bodyH / 2f + 2.6f, bodyW, bodyH);

        using (var bb = new SolidBrush(Color.FromArgb((int)(255 * a), ink)))
            g.FillRectangle(bb, bodyRect);

        using (var pen = new Pen(Color.FromArgb((int)(255 * a), ink), 1.7f))
            g.DrawArc(pen, cx - bodyW * 0.36f, bodyRect.Y - bodyW * 0.58f, bodyW * 0.72f, bodyW * 0.72f, 180f, 180f);
    }

    private void DrawBar(Graphics g, int alpha)
    {
        // 锁定态一条控制条都不画：能点的只有右上角那枚小锁，
        // 功能按钮要是还能浮出来，"锁"就白锁了
        if (_style.Locked) return;

        // 分层窗口的命中测试看 alpha：alpha 为 0 的区域鼠标直接穿透。
        // 所以控制条隐藏时也要留一层几乎看不见的底（alpha≈8），保证条区能收到 hover。
        var a = alpha * _barFade / 100;
        var keepHit = _barFade <= 0;

        var padX = Math.Min(28f, Width * 0.05f);
        var bgRect = new RectangleF(_barRect.X + padX, _barRect.Y + 2f,
            _barRect.Width - padX * 2f, BarH - 6f);

        using (var bgPath = Rounded(bgRect, (BarH - 6f) / 2f))
        {
            var fa = keepHit ? 8 : (int)(a * 0.80);
            using (var bg = new SolidBrush(Color.FromArgb(fa, 6, 7, 11)))
                g.FillPath(bg, bgPath);
            if (!keepHit)
            {
                using var edge = new Pen(Color.FromArgb((int)(a * 0.12), 255, 255, 255), 1f);
                g.DrawPath(edge, bgPath);
            }
        }

        if (_barFade <= 0) return;
        Dbg($"drawbar a={a} rect={_barRect} w={Width} h={Height}");

        using var icon = new Font("Segoe MDL2 Assets", 12.5f, FontStyle.Regular, GraphicsUnit.Pixel);

        for (var i = 0; i < Glyphs.Length; i++)
        {
            var r = BtnRect(i);
            var hot = i == _hotBtn;

            using (var b = new SolidBrush(Color.FromArgb((int)(a * (hot ? 0.22 : 0.13)), 255, 255, 255)))
                g.FillEllipse(b, r);

            var glyph = Glyphs[i];
            if (i == 1) glyph = _bridge.IsPlaying ? "\uE769" : "\uE768";
            if (i == 3) glyph = _style.Locked ? "\uE785" : "\uE72E";

            using var brush = new SolidBrush(Color.FromArgb((int)(a * (hot ? 1.0 : 0.86)),
                hot ? _style.CurrentColor : Color.FromArgb(240, 240, 244)));
            using var sf = new StringFormat
            { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
            g.DrawString(glyph, icon, brush, r, sf);
        }
    }

    private int HitBar(Point p)
    {
        for (var i = 0; i < Glyphs.Length; i++)
            if (BtnRect(i).Contains(p)) return i;
        return -1;
    }

    private void WakeBar()
    {
        // 锁定态没有控制条可弹，只有右上角那枚小锁，靠 Tick 的光标轮询来亮
        if (_style.Locked) return;
        _hoverTimer.Stop();
        _barVisible = true;
        if (_barFade < 100) { _barFade = 100; Dbg("wake bar=100"); Redraw(); }
    }

    private static void Dbg(string s)
    {
        try
        {
            File.AppendAllText(Path.Combine(Path.GetTempPath(), "dm-lyric-win.log"),
                $"{DateTime.Now:HH:mm:ss.fff} {s}\r\n");
        }
        catch { }
    }

    private void ScheduleHideBar()
    {
        if (!_style.BarAutoHide) return;
        _hoverTimer.Stop();
        _hoverTimer.Start();
    }

    // ---------------- 鼠标 ----------------

    private bool _movedOnce;
    private bool _lastHitInside = true;

    private void OnMouseMove(object? sender, MouseEventArgs e)
    {
        if (!_movedOnce) { _movedOnce = true; Dbg("mousemove first at " + e.Location); }

        // 锁定态走到这里的鼠标只可能在右上角小锁上（其余区域命中测试直接穿透）
        if (_style.Locked)
        {
            var onBadge = LockHintRect.Contains(e.Location);
            if (onBadge != _badgeHot) { _badgeHot = onBadge; Redraw(); }
            return;
        }

        if (_dragging && !_style.Locked)
        {
            var p = Cursor.Position;
            var nx = _dragOrigin.X + (p.X - _dragStart.X);
            var ny = _dragOrigin.Y + (p.Y - _dragStart.Y);
            Location = new Point(nx, ny);
            Redraw();
            return;
        }

        var hot = _barVisible ? HitBar(e.Location) : -1;
        if (hot != _hotBtn)
        {
            _hotBtn = hot;
            Redraw();
        }

        if (_bodyRect.Contains(e.Location) || _barRect.Contains(e.Location))
            WakeBar();
        else
            ScheduleHideBar();
    }

    private void OnMouseDown(object? sender, MouseEventArgs e)
    {
        Dbg($"down raw {e.Location} btn={e.Button} locked={_style.Locked}");

        if (_style.Locked)
        {
            // 锁定态唯一能点的是右上角小锁，点它 = 解锁；
            // 控制条那排功能按钮这时候故意一个都不响应，否则"锁"就没意义了
            Dbg($"down locked at {e.Location} badge={LockHintRect.Contains(e.Location)}");
            if (e.Button == MouseButtons.Left && LockHintRect.Contains(e.Location)) Unlock();
            return;
        }

        if (e.Button != MouseButtons.Left) return;

        var btn = _barVisible ? HitBar(e.Location) : -1;
        Dbg($"down at {e.Location} btn={btn} barVisible={_barVisible} bar={_barRect}");
        if (btn >= 0)
        {
            DoButton(btn);
            return;
        }

        if (_bodyRect.Contains(e.Location))
        {
            _dragging = true;
            _dragStart = Cursor.Position;
            _dragOrigin = Location;
            Capture = true;
        }
    }

    private void OnMouseUp(object? sender, MouseEventArgs e)
    {
        if (!_dragging) return;
        _dragging = false;
        Capture = false;
        // 落在屏幕外就拉回来，别把条拖丢了
        var wa = Screen.FromPoint(Cursor.Position).WorkingArea;
        var x = Math.Clamp(Location.X, wa.Left, Math.Max(wa.Left, wa.Right - Width));
        var y = Math.Clamp(Location.Y, wa.Top, Math.Max(wa.Top, wa.Bottom - Height));
        if (x != Location.X || y != Location.Y) Location = new Point(x, y);
        _style.Left = Location.X;
        _style.Top = Location.Y;
        _style.Save();
    }

    private void DoButton(int i)
    {
        switch (i)
        {
            case 0: _bridge.PrevTrack(); break;
            case 1: _bridge.TogglePlay(); break;
            case 2: _bridge.NextTrack(); break;
            case 3:
                _style.Locked = true;
                ApplyStyle(_style, true);
                // 锁定后把小锁亮 1.3 秒，让人看见"锁在这儿、划过歌词还能点它"，
                // 之后交给 Tick 的宽限计时自动收起
                _barVisible = false;
                _barFade = 0;
                _badgeVisible = true;
                _badgeFade = 100;
                _lastInsideAt = Environment.TickCount64;
                Dbg("locked");
                Redraw();
                return;
            case 4: OpenSettings(); return;
            case 5:
                _closing = true;
                _bridge.HideDesktopLyric();
                return;
        }
        _lastIdx = int.MinValue;
        Redraw();
    }

    public void OpenSettings()
    {
        using var f = new LyricSettingsForm(_style.Clone(), (s, save) => ApplyStyle(s, save));
        f.ShowDialog();
    }

    // ---------------- 命中测试：条外一律穿透 ----------------

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == WM_NCHITTEST)
        {
            var screen = new Point(unchecked((short)(long)m.LParam), unchecked((short)((long)m.LParam >> 16)));

            // 坐标一律用「ULW 实际贴图矩形」比对：既不用 PointToClient（150% 下会偏），
            // 也不用 GetWindowRect（ULW 分层窗口实测偏 27,133）。
            // 偏一点点，锁定态的控制条就收不到鼠标，用户再也点不到解锁。
            var inWin = _screenRect.Width > 0 && _screenRect.Contains(screen);

            if (_style.Locked)
            {
                // 锁定 = 整窗穿透（点桌面、点下面的窗口都不受影响），
                // 只有右上角那枚小锁可点，点它就解锁。
                var inBadge = BadgeScreenRect.Contains(screen);
                m.Result = (IntPtr)(inBadge ? HTCLIENT : HTTRANSPARENT);
                return;
            }

            if (inWin != _lastHitInside) { _lastHitInside = inWin; Dbg("hit " + inWin + " at " + screen); }

            m.Result = (IntPtr)(inWin ? HTCLIENT : HTTRANSPARENT);
            return;
        }

        base.WndProc(ref m);
    }

    /// <summary>锁定时条体右上角那枚小锁（客户坐标）。</summary>
    private Rectangle LockHintRect
    {
        get
        {
            const int s = 30;
            var x = Math.Max(2, Width - s - 10);
            return new Rectangle(x, 8, s, s);
        }
    }

    /// <summary>同一枚小锁换算到屏幕坐标，用来做命中判断（和贴图矩形同一套像素）。</summary>
    private Rectangle BadgeScreenRect
    {
        get
        {
            if (_screenRect.Width <= 0) return Rectangle.Empty;
            var r = LockHintRect;
            return new Rectangle(_screenRect.X + r.X, _screenRect.Y + r.Y, r.Width, r.Height);
        }
    }

    /// <summary>解锁：收掉小锁，把控制条亮出来，让用户立刻看到能点了。</summary>
    private void Unlock()
    {
        _style.Locked = false;
        ApplyStyle(_style, true);
        _badgeVisible = false;
        _badgeFade = 0;
        _badgeHot = false;
        _barVisible = true;
        _barFade = 100;
        Dbg("unlocked");
        Redraw();
    }

    protected override void OnResize(EventArgs e)
    {
        base.OnResize(e);
        // 命中测试用的矩形跟着窗口尺寸走，不然缩小后老矩形还留着，鼠标位置全对不上
        _bodyRect = new RectangleF(0, 0, Width, Math.Max(0, Height - BarH));
        _barRect = new RectangleF(0, Height - BarH, Width, BarH);
    }

    // ---------------- 分层窗口搬运 ----------------

    private void EnsureSurface()
    {
        if (_memDc != IntPtr.Zero && _dibW == Width && _dibH == Height) return;
        ReleaseSurface();

        var w = Math.Max(1, Width);
        var h = Math.Max(1, Height);

        var bmi = new BITMAPINFO();
        bmi.bmiColors = new int[3];
        bmi.bmiHeader.biSize = Marshal.SizeOf<BITMAPINFOHEADER>();
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;   // 负值 = top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = 0;    // BI_RGB
        bmi.bmiHeader.biSizeImage = w * h * 4;

        _dib = CreateDIBSection(IntPtr.Zero, ref bmi, 0, out _dibBits, IntPtr.Zero, 0);
        _dibW = w;
        _dibH = h;

        if (_dib == IntPtr.Zero)
        {
            PlayerBridge.Log("CreateDIBSection fail err=" + Marshal.GetLastWin32Error());
            return;
        }

        var screenDc = GetDC(IntPtr.Zero);
        _memDc = CreateCompatibleDC(screenDc);
        ReleaseDC(IntPtr.Zero, screenDc);
        _oldDib = SelectObject(_memDc, _dib);

        // 用 32bpp 位图绘制，再整块拷进 DIB：
        // Graphics.FromHdc 画到 DC 上会丢 alpha（GDI+ 把它当无 alpha 的屏幕 DC），整条会变成不透明黑块。
        _bmp = new Bitmap(w, h, PixelFormat.Format32bppPArgb);
        _g = Graphics.FromImage(_bmp);
        _g.SmoothingMode = SmoothingMode.AntiAlias;
        _g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
        _g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        _g.PixelOffsetMode = PixelOffsetMode.HighQuality;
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

        // 位图 → DIB（预乘 alpha 原样搬，ULW 要的就是这个）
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

        var screenDc = GetDC(IntPtr.Zero);
        try
        {
            var size = new SIZE(Width, Height);
            var src = new POINT(0, 0);
            var dst = new POINT(Left, Top);

            // 这个矩形就是我真正把像素贴到屏幕上的位置，命中/悬停一律以它为准。
            // GetWindowRect 在这类 ULW 分层窗口上会给出偏掉的值（实测偏 27,133），
            // PointToClient 在 150% 缩放下也会错，所以谁都不信，只信自己贴的那一下。
            _screenRect = new Rectangle(dst.X, dst.Y, size.CX, size.CY);
            var blend = new BLENDFUNCTION
            {
                BlendOp = 0,
                BlendFlags = 0,
                SourceConstantAlpha = 255,
                AlphaFormat = 1,
            };

            var ok = UpdateLayeredWindow(Handle, screenDc, ref dst, ref size, _memDc, ref src, 0, ref blend, 2);
            if (!ok && _logBudget > 0)
                PlayerBridge.Log($"ulw FAIL err={Marshal.GetLastWin32Error()} size={Width}x{Height} dst={Left},{Top}");
        }
        finally
        {
            ReleaseDC(IntPtr.Zero, screenDc);
        }
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        Redraw();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _timer.Dispose();
            _hoverTimer.Dispose();
            ReleaseSurface();
        }
        base.Dispose(disposing);
    }

    // ---------------- 圆角路径 ----------------

    private static GraphicsPath Rounded(RectangleF r, float radius)
    {
        var p = new GraphicsPath();
        var d = Math.Min(radius * 2, Math.Min(r.Width, r.Height));
        p.AddArc(r.X, r.Y, d, d, 180, 90);
        p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }

    // ---------------- Win32 ----------------

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT { public int X, Y; public POINT(int x, int y) { X = x; Y = y; } }

    [StructLayout(LayoutKind.Sequential)]
    private struct SIZE { public int CX, CY; public SIZE(int w, int h) { CX = w; CY = h; } }

    [StructLayout(LayoutKind.Sequential, Pack = 1)]
    private struct BLENDFUNCTION
    {
        public byte BlendOp, BlendFlags, SourceConstantAlpha, AlphaFormat;
    }

    [DllImport("user32.dll")] private static extern IntPtr GetDC(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern int ReleaseDC(IntPtr hWnd, IntPtr hDC);
    [DllImport("gdi32.dll")] private static extern IntPtr CreateCompatibleDC(IntPtr hDC);
    [DllImport("gdi32.dll")] private static extern bool DeleteDC(IntPtr hDC);
    [DllImport("gdi32.dll")] private static extern IntPtr SelectObject(IntPtr hDC, IntPtr hObj);
    [DllImport("gdi32.dll")] private static extern bool DeleteObject(IntPtr hObj);
    [DllImport("user32.dll")] private static extern int GetWindowLong(IntPtr hWnd, int nIndex);
    [DllImport("user32.dll")] private static extern int SetWindowLong(IntPtr hWnd, int nIndex, int dwNewLong);
    private const int GWL_EXSTYLE = -20;

    [StructLayout(LayoutKind.Sequential)]
    private struct RECT { public int L, T, R, B; }

    [DllImport("user32.dll")] private static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
    // 两个都只是留着排查用，命中判定一律走 _screenRect

    /// <summary>光标是否落在歌词窗口的屏幕矩形内（物理像素，直接用贴图矩形比对）。</summary>
    private bool CursorOverWindow()
    {
        if (_screenRect.Width <= 0) return false;
        return _screenRect.Contains(Cursor.Position);
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UpdateLayeredWindow(IntPtr hWnd, IntPtr hdcDst,
        ref POINT pptDst, ref SIZE psize, IntPtr hdcSrc, ref POINT pptSrc,
        int crKey, ref BLENDFUNCTION pblend, int dwFlags);
}