using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Linq;
using System.Windows.Forms;

namespace DreamMusic.Shell;

/// <summary>
/// 桌面歌词设置面板（自绘）。
/// 这里的坑：WinForms 原生控件 + 150% DPI + 深色主题，坐标会被系统再缩一遍，
/// 布局不是叠成一团就是右边空一条。所以除了字体下拉，全部自己画，
/// 坐标一律用逻辑像素（= 物理 / DPI 缩放），跟鼠标事件的坐标天然一致。
/// </summary>
public sealed class LyricSettingsForm : Form
{
    private readonly Action<LyricStyle, bool> _apply;
    private LyricStyle _s;

    private const int W = 460;
    private const int H = 640;

    private static readonly Color Bg = Color.FromArgb(15, 16, 20);
    private static readonly Color Bg2 = Color.FromArgb(27, 28, 34);
    private static readonly Color Bg3 = Color.FromArgb(36, 38, 46);
    private static readonly Color Line = Color.FromArgb(46, 48, 56);
    private static readonly Color Ink = Color.FromArgb(240, 238, 232);
    private static readonly Color Ink2 = Color.FromArgb(146, 145, 138);
    private static readonly Color Ink3 = Color.FromArgb(104, 103, 98);
    private static readonly Color Acc = Color.FromArgb(0, 212, 146);

    private readonly Canvas _canvas;
    private readonly ComboBox _family = new() { DropDownStyle = ComboBoxStyle.DropDownList };

    // 交互区域
    private Rectangle _rSizeTrack, _rSizeKnob;
    private Rectangle _rBold, _rItalic;
    private Rectangle _rOne, _rTwo, _rLayout;
    private Rectangle _rPast, _rCurrent, _rFuture, _rWordSung, _rWordUnsung;
    private Rectangle _rOpacityTrack, _rOpacityKnob;
    private Rectangle _rStrokeTrack, _rStrokeKnob;
    private Rectangle _rVertical, _rTrans, _rBackdrop, _rWord;
    private Rectangle _rReset, _rDone;

    private enum Drag { None, Size, Opacity, Stroke }
    private Drag _drag = Drag.None;
    private string _hover = "";
    private string _press = "";

    public LyricSettingsForm(LyricStyle style, Action<LyricStyle, bool> apply)
    {
        _s = style;
        _apply = apply;

        AutoScaleMode = AutoScaleMode.None;
        Text = "桌面歌词设置";
        FormBorderStyle = FormBorderStyle.FixedDialog;
        StartPosition = FormStartPosition.CenterScreen;
        MaximizeBox = false;
        MinimizeBox = false;
        ShowInTaskbar = false;
        TopMost = true;
        BackColor = Bg;
        ForeColor = Ink;
        Font = new Font("Microsoft YaHei UI", 9f);
        ClientSize = new Size(W, H);
        DoubleBuffered = true;
        KeyPreview = true;
        KeyDown += (_, e) => { if (e.KeyCode == Keys.Escape) Close(); };

        _canvas = new Canvas { Dock = DockStyle.Fill, Owner = this };
        Controls.Add(_canvas);

        _family.FlatStyle = FlatStyle.Flat;
        _family.BackColor = Bg2;
        _family.ForeColor = Ink;
        _family.Font = new Font("Microsoft YaHei UI", 9f);
        foreach (var f in FontFamily.Families.Select(f => f.Name).Distinct().OrderBy(n => n))
            _family.Items.Add(f);
        _family.SelectedIndexChanged += (_, _) =>
        {
            if (_family.SelectedItem is string name) { _s.FontFamily = name; Preview(); }
        };
        _canvas.Controls.Add(_family);

        LayoutRects();
        SyncFromStyle();
        FormClosing += (_, _) => _apply(_s, true);
        Resize += (_, _) => LayoutRects();
    }

    // ---------------- 布局（逻辑像素） ----------------

    private void LayoutRects()
    {
        var w = _canvas.ClientSize.Width;
        var pad = 22;
        var inner = w - pad * 2;

        _rSizeTrack = new Rectangle(pad, 108, inner, 18);
        _rSizeKnob = KnobRect(_rSizeTrack, (_s.FontSize - 16f) / (76f - 16f));

        _family.SetBounds(pad, 150, inner, 28);

        _rBold = new Rectangle(pad, 186, 74, 20);
        _rItalic = new Rectangle(pad + 84, 186, 74, 20);

        _rOne = new Rectangle(pad, 236, 74, 20);
        _rTwo = new Rectangle(pad + 84, 236, 74, 20);
        _rLayout = new Rectangle(pad + 172, 232, inner - 172, 28);

        var sw = 122;
        _rPast = new Rectangle(pad, 314, sw, 28);
        _rCurrent = new Rectangle(pad + sw + 10, 314, sw, 28);
        _rFuture = new Rectangle(pad + (sw + 10) * 2, 314, sw, 28);

        var sw2 = 203;
        _rWordSung = new Rectangle(pad, 372, sw2, 28);
        _rWordUnsung = new Rectangle(pad + sw2 + 10, 372, sw2, 28);

        _rOpacityTrack = new Rectangle(pad, 468, inner, 18);
        _rOpacityKnob = KnobRect(_rOpacityTrack, (float)(_s.Opacity * 100 - 15) / 85f);

        _rStrokeTrack = new Rectangle(pad, 514, inner, 18);
        _rStrokeKnob = KnobRect(_rStrokeTrack, _s.StrokeWidth / 5f);

        _rVertical = new Rectangle(pad, 544, 84, 20);
        _rTrans = new Rectangle(pad + 94, 544, 84, 20);
        _rBackdrop = new Rectangle(pad + 188, 544, 96, 20);
        _rWord = new Rectangle(pad + 294, 544, 96, 20);

        _rReset = new Rectangle(pad, H - 54, 120, 34);
        _rDone = new Rectangle(w - pad - 120, H - 54, 120, 34);
    }

    private static Rectangle KnobRect(Rectangle track, float t)
    {
        t = Math.Clamp(t, 0f, 1f);
        var cx = track.X + (int)Math.Round(t * track.Width);
        return new Rectangle(cx - 8, track.Y + track.Height / 2 - 8, 16, 16);
    }

    // ---------------- 绘制 ----------------

    private void PaintAll(Graphics g)
    {
        g.SmoothingMode = SmoothingMode.AntiAlias;
        g.TextRenderingHint = System.Drawing.Text.TextRenderingHint.ClearTypeGridFit;
        g.Clear(Bg);

        var w = _canvas.ClientSize.Width;

        using (var f = new Font("Microsoft YaHei UI", 15f, FontStyle.Bold))
        using (var b = new SolidBrush(Ink))
            g.DrawString("桌面歌词", f, b, 22, 12);

        using (var f = new Font("Microsoft YaHei UI", 8.6f))
        using (var b = new SolidBrush(Ink3))
            g.DrawString("文字、布局、颜色都会立刻生效", f, b, 22, 42);

        Group(g, "文字", 66);
        Label(g, "字号", 88);
        Value(g, Math.Round(_s.FontSize) + " px", 88);
        Track(g, _rSizeTrack, _rSizeKnob, (_s.FontSize - 16f) / 60f);

        Label(g, "字体", 132);

        Chk(g, _rBold, "粗体", _s.Bold, "bold");
        Chk(g, _rItalic, "斜体", _s.Italic, "italic");

        Group(g, "布局", 210);
        Radio(g, _rOne, "单行", _s.LineCount <= 1, "one");
        Radio(g, _rTwo, "双行", _s.LineCount >= 2, "two");
        Combo(g, _rLayout, _s.TwoLineLayout == "prev" ? "上一句 + 当前句" : "当前句 + 下一句", "layout");

        Group(g, "颜色", 268);
        Label(g, "已播 / 当前 / 未播", 290);
        Swatch(g, _rPast, Color.FromArgb(_s.ColorPast), "past");
        Swatch(g, _rCurrent, Color.FromArgb(_s.ColorCurrent), "current");
        Swatch(g, _rFuture, Color.FromArgb(_s.ColorFuture), "future");

        Label(g, "逐字 · 已唱 / 未唱", 348);
        Swatch(g, _rWordSung, Color.FromArgb(_s.ColorWordSung), "wordsung");
        Swatch(g, _rWordUnsung, Color.FromArgb(_s.ColorWordUnsung), "wordunsung");

        Group(g, "外观", 420);
        Label(g, "透明度", 444);
        Value(g, (int)Math.Round(_s.Opacity * 100) + "%", 444);
        Track(g, _rOpacityTrack, _rOpacityKnob, (float)(_s.Opacity * 100 - 15) / 85f);

        Label(g, "描边", 490);
        Value(g, _s.StrokeWidth.ToString("0.0"), 490);
        Track(g, _rStrokeTrack, _rStrokeKnob, _s.StrokeWidth / 5f);

        Chk(g, _rVertical, "竖排", _s.Vertical, "vertical");
        Chk(g, _rTrans, "译文", _s.ShowTranslation, "trans");
        Chk(g, _rBackdrop, "底色板", _s.ShowBackdrop, "backdrop");
        Chk(g, _rWord, "逐字", _s.WordHighlight, "word");

        Btn(g, _rReset, "恢复默认", false, "reset");
        Btn(g, _rDone, "完成", true, "done");

        _ = w;
    }

    private void Group(Graphics g, string text, int y)
    {
        using (var f = new Font("Microsoft YaHei UI", 8.6f, FontStyle.Bold))
        using (var b = new SolidBrush(Acc))
            g.DrawString(text, f, b, 22, y);

        using var p = new Pen(Line, 1f);
        g.DrawLine(p, 22, y + 21, _canvas.ClientSize.Width - 22, y + 21);
    }

    private void Label(Graphics g, string text, int y)
    {
        using var f = new Font("Microsoft YaHei UI", 9f);
        using var b = new SolidBrush(Ink2);
        g.DrawString(text, f, b, 22, y);
    }

    private void Value(Graphics g, string text, int y)
    {
        using var f = new Font("Microsoft YaHei UI", 9f, FontStyle.Bold);
        using var b = new SolidBrush(Acc);
        var sz = g.MeasureString(text, f);
        g.DrawString(text, f, b, _canvas.ClientSize.Width - 22 - sz.Width, y);
    }

    private void Track(Graphics g, Rectangle track, Rectangle knob, float t)
    {
        t = Math.Clamp(t, 0f, 1f);
        var cy = track.Y + track.Height / 2;
        var x0 = track.X + 8;
        var x1 = track.Right - 8;

        using (var bg = new Pen(Line, 4f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            g.DrawLine(bg, x0, cy, x1, cy);

        var kx = x0 + (int)Math.Round(t * (x1 - x0));
        using (var fg = new Pen(Acc, 4f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            g.DrawLine(fg, x0, cy, kx, cy);

        using (var b = new SolidBrush(Color.FromArgb(240, 240, 244)))
            g.FillEllipse(b, kx - 8, cy - 8, 16, 16);
        using (var p = new Pen(Color.FromArgb(60, 0, 0, 0), 1f))
            g.DrawEllipse(p, kx - 8, cy - 8, 16, 16);
    }

    private void Chk(Graphics g, Rectangle r, string text, bool on, string id)
    {
        var box = new Rectangle(r.X, r.Y + (r.Height - 15) / 2, 15, 15);
        using (var b = new SolidBrush(on ? Acc : Bg2))
            FillRound(g, box, 4, b);
        using (var p = new Pen(on ? Acc : Line, 1f))
            g.DrawPath(p, Round(box, 4));

        if (on)
        {
            using var pen = new Pen(Color.FromArgb(8, 26, 20), 1.8f)
            { StartCap = LineCap.Round, EndCap = LineCap.Round };
            g.DrawLines(pen, new[]
            {
                new PointF(box.X + 3.6f, box.Y + 7.8f),
                new PointF(box.X + 6.4f, box.Y + 10.6f),
                new PointF(box.X + 11.4f, box.Y + 4.6f),
            });
        }

        using var f = new Font("Microsoft YaHei UI", 9f);
        using var br = new SolidBrush(_hover == id ? Ink : Ink2);
        g.DrawString(text, f, br, r.X + 22, r.Y + (r.Height - 17) / 2f);
    }

    private void Radio(Graphics g, Rectangle r, string text, bool on, string id)
    {
        var cx = r.X + 7;
        var cy = r.Y + r.Height / 2;
        using (var b = new SolidBrush(Bg2)) g.FillEllipse(b, cx - 7, cy - 7, 14, 14);
        using (var p = new Pen(on ? Acc : Line, 1.4f)) g.DrawEllipse(p, cx - 7, cy - 7, 14, 14);
        if (on)
            using (var b = new SolidBrush(Acc)) g.FillEllipse(b, cx - 3, cy - 3, 6, 6);

        using var f = new Font("Microsoft YaHei UI", 9f);
        using var br = new SolidBrush(_hover == id ? Ink : Ink2);
        g.DrawString(text, f, br, r.X + 20, r.Y + (r.Height - 17) / 2f);
    }

    private void Combo(Graphics g, Rectangle r, string text, string id)
    {
        using (var b = new SolidBrush(_hover == id ? Bg3 : Bg2)) FillRound(g, r, 6, b);
        using (var p = new Pen(Line, 1f)) g.DrawPath(p, Round(r, 6));

        using var f = new Font("Microsoft YaHei UI", 9f);
        using var br = new SolidBrush(Ink);
        g.DrawString(text, f, br, r.X + 10, r.Y + (r.Height - 17) / 2f);

        var ax = r.Right - 18;
        var ay = r.Y + r.Height / 2 - 2;
        using var ap = new Pen(Ink3, 1.6f) { StartCap = LineCap.Round, EndCap = LineCap.Round };
        g.DrawLines(ap, new[]
        {
            new PointF(ax - 4, ay), new PointF(ax, ay + 4), new PointF(ax + 4, ay),
        });
    }

    private void Swatch(Graphics g, Rectangle r, Color c, string id)
    {
        using (var b = new SolidBrush(_hover == id ? Bg3 : Bg2)) FillRound(g, r, 6, b);
        using (var p = new Pen(Line, 1f)) g.DrawPath(p, Round(r, 6));

        // 色点按真实 alpha 叠在面板底色上，跟歌词里看到的深浅一致
        var dot = new Rectangle(r.X + 10, r.Y + r.Height / 2 - 7, 14, 14);
        var over = Blend(Bg2, c);
        using (var b = new SolidBrush(over)) g.FillEllipse(b, dot);
        using (var p = new Pen(Color.FromArgb(70, 255, 255, 255), 1f)) g.DrawEllipse(p, dot);

        var pct = (int)Math.Round(c.A / 255.0 * 100);
        using var f = new Font("Consolas", 8.2f);
        using var br = new SolidBrush(Ink2);
        g.DrawString($"{pct}%", f, br, r.X + 30, r.Y + (r.Height - 14) / 2f);
    }

    private static Color Blend(Color back, Color over)
    {
        var a = over.A / 255.0;
        return Color.FromArgb(
            (int)(over.R * a + back.R * (1 - a)),
            (int)(over.G * a + back.G * (1 - a)),
            (int)(over.B * a + back.B * (1 - a)));
    }

    private void Btn(Graphics g, Rectangle r, string text, bool primary, string id)
    {
        var hot = _hover == id;
        var back = primary
            ? (hot ? Color.FromArgb(22, 230, 164) : Acc)
            : (hot ? Bg3 : Bg2);

        using (var b = new SolidBrush(back)) FillRound(g, r, 8, b);
        if (!primary)
            using (var p = new Pen(Line, 1f)) g.DrawPath(p, Round(r, 8));

        using var f = new Font("Microsoft YaHei UI", 9.5f, primary ? FontStyle.Bold : FontStyle.Regular);
        using var br = new SolidBrush(primary ? Color.FromArgb(8, 26, 20) : Ink);
        var sz = g.MeasureString(text, f);
        g.DrawString(text, f, br, r.X + (r.Width - sz.Width) / 2, r.Y + (r.Height - sz.Height) / 2 + 1);
    }

    private static GraphicsPath Round(Rectangle r, int radius)
    {
        var p = new GraphicsPath();
        var d = radius * 2;
        p.AddArc(r.X, r.Y, d, d, 180, 90);
        p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure();
        return p;
    }

    private static void FillRound(Graphics g, Rectangle r, int radius, Brush b)
    {
        using var p = Round(r, radius);
        g.FillPath(b, p);
    }

    // ---------------- 命中 ----------------

    private string Hit(Point p)
    {
        if (_rSizeKnob.Contains(p) || _rSizeTrack.Contains(p)) return "size";
        if (_rOpacityKnob.Contains(p) || _rOpacityTrack.Contains(p)) return "opacity";
        if (_rStrokeKnob.Contains(p) || _rStrokeTrack.Contains(p)) return "stroke";
        if (_rBold.Contains(p)) return "bold";
        if (_rItalic.Contains(p)) return "italic";
        if (_rOne.Contains(p)) return "one";
        if (_rTwo.Contains(p)) return "two";
        if (_rLayout.Contains(p)) return "layout";
        if (_rPast.Contains(p)) return "past";
        if (_rCurrent.Contains(p)) return "current";
        if (_rFuture.Contains(p)) return "future";
        if (_rWordSung.Contains(p)) return "wordsung";
        if (_rWordUnsung.Contains(p)) return "wordunsung";
        if (_rVertical.Contains(p)) return "vertical";
        if (_rTrans.Contains(p)) return "trans";
        if (_rBackdrop.Contains(p)) return "backdrop";
        if (_rWord.Contains(p)) return "word";
        if (_rReset.Contains(p)) return "reset";
        if (_rDone.Contains(p)) return "done";
        return "";
    }

    private void Down(Point p)
    {
        var id = Hit(p);
        _press = id;

        switch (id)
        {
            case "size":
            case "opacity":
            case "stroke":
                _drag = id switch
                {
                    "size" => Drag.Size,
                    "opacity" => Drag.Opacity,
                    _ => Drag.Stroke,
                };
                DragTo(p);
                return;

            case "bold": _s.Bold = !_s.Bold; break;
            case "italic": _s.Italic = !_s.Italic; break;
            case "one": _s.LineCount = 1; break;
            case "two": _s.LineCount = 2; break;
            case "layout": _s.TwoLineLayout = _s.TwoLineLayout == "prev" ? "next" : "prev"; break;
            case "vertical": _s.Vertical = !_s.Vertical; break;
            case "trans": _s.ShowTranslation = !_s.ShowTranslation; break;
            case "backdrop": _s.ShowBackdrop = !_s.ShowBackdrop; break;
            case "word": _s.WordHighlight = !_s.WordHighlight; break;

            case "past": PickColor(() => _s.ColorPast, c => _s.ColorPast = c); break;
            case "current": PickColor(() => _s.ColorCurrent, c => _s.ColorCurrent = c); break;
            case "future": PickColor(() => _s.ColorFuture, c => _s.ColorFuture = c); break;
            case "wordsung": PickColor(() => _s.ColorWordSung, c => _s.ColorWordSung = c); break;
            case "wordunsung": PickColor(() => _s.ColorWordUnsung, c => _s.ColorWordUnsung = c); break;

            case "reset":
                var keepL = _s.Left; var keepT = _s.Top; var keepK = _s.Locked;
                _s = new LyricStyle { Left = keepL, Top = keepT, Locked = keepK };
                SyncFromStyle();
                break;

            case "done":
                Close();
                return;

            default:
                return;
        }

        LayoutRects();
        Preview();
        _canvas.Invalidate();
    }

    private void DragTo(Point p)
    {
        float T(Rectangle track) => Math.Clamp((p.X - track.X - 8f) / (track.Width - 16f), 0f, 1f);

        switch (_drag)
        {
            case Drag.Size:
                _s.FontSize = MathF.Round(16 + T(_rSizeTrack) * 60);
                break;
            case Drag.Opacity:
                _s.Opacity = Math.Round((15 + T(_rOpacityTrack) * 85) / 100.0, 2);
                break;
            case Drag.Stroke:
                _s.StrokeWidth = MathF.Round(T(_rStrokeTrack) * 50) / 10f;
                break;
            default:
                return;
        }

        LayoutRects();
        Preview();
        _canvas.Invalidate();
    }

    private void PickColor(Func<int> get, Action<int> set)
    {
        using var dlg = new ColorDialog { FullOpen = true, Color = Color.FromArgb(get()) };
        if (dlg.ShowDialog(this) != DialogResult.OK) return;
        set(dlg.Color.ToArgb());
        _canvas.Invalidate();
    }

    private void SyncFromStyle()
    {
        if (_family.Items.Count > 0)
        {
            var i = _family.Items.IndexOf(_s.FontFamily);
            _family.SelectedIndex = i >= 0 ? i : 0;
        }
        LayoutRects();
        _canvas.Invalidate();
    }

    private void Preview() => _apply(_s, false);

    // ---------------- 画布 ----------------

    private sealed class Canvas : Panel
    {
        public LyricSettingsForm Owner = null!;

        public Canvas()
        {
            DoubleBuffered = true;
            ResizeRedraw = true;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer |
                     ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
            BackColor = Bg;
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            Owner.PaintAll(e.Graphics);
            base.OnPaint(e);
        }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            Owner.Down(e.Location);
            base.OnMouseDown(e);
        }

        protected override void OnMouseMove(MouseEventArgs e)
        {
            if (Owner._drag != Drag.None)
            {
                Owner.DragTo(e.Location);
                return;
            }

            var id = Owner.Hit(e.Location);
            if (id != Owner._hover)
            {
                Owner._hover = id;
                Cursor = id.Length > 0 ? Cursors.Hand : Cursors.Default;
                Invalidate();
            }
            base.OnMouseMove(e);
        }

        protected override void OnMouseUp(MouseEventArgs e)
        {
            if (Owner._drag != Drag.None)
            {
                Owner._drag = Drag.None;
                Owner.Preview();
            }
            base.OnMouseUp(e);
        }

        protected override void OnMouseLeave(EventArgs e)
        {
            if (Owner._hover.Length > 0)
            {
                Owner._hover = "";
                Invalidate();
            }
            base.OnMouseLeave(e);
        }
    }
}