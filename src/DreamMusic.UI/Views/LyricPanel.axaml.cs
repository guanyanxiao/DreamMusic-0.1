using Avalonia;
using Avalonia.Controls;
using Avalonia.Input;
using Avalonia.Interactivity;
using Avalonia.Media;
using DreamMusic.Core;
using DreamMusic.Modules;

namespace DreamMusic.Views;

/// <summary>
/// 动态歌词面板：逐字高亮 + 弹簧跳动。主界面内嵌一个，电脑端悬浮歌词窗里再放一个。
/// 面板自己没有定时器：由 MainView 唯一的计时器在“正在播放”时驱动 Tick()，暂停即停。
/// </summary>
public partial class LyricPanel : UserControl, ILifecycleAware
{
    private const double TextOutlineBlurRadius = 1.5;

    private readonly SpringBounceLyricEffect _effect = new();
    private readonly ScaleTransform _scale = new(1, 1);
    private readonly TranslateTransform _translate = new(0, 0);
    private readonly DropShadowEffect _glow = new()
    {
        BlurRadius = 8,
        OffsetX = 0,
        OffsetY = 0,
        Opacity = 0.7,
        Color = Colors.Black
    };

    private readonly List<TextBlock> _blocks = new();
    private IReadOnlyList<LyricLine> _lines = Array.Empty<LyricLine>();
    private int _lineIndex = -1;
    private int _activeSyllable = -2;
    private IBrush _foreground = Brushes.White;
    private double _currentSize = 26;
    private double _bounceIntensity = 1;
    private FontFamily _fontFamily = FontFamily.Default;
    private bool _expandedMode;
    private bool _singleLineMode;
    private bool _bounceEnabled = true;
    private bool _outlineEnabled;
    private bool _windowDragEnabled;
    // 用户偏好的歌词样式：Auto=按数据自动；Word=逐字点亮；Sentence=整句渐入
    private LyricStylePreference _preferredStyle = LyricStylePreference.Auto;
    // 本次播放实际生效的样式（非逐字数据会被强制为整句）
    private LyricRenderStyle _activeStyle = LyricRenderStyle.Sentence;

    /// <summary>当前歌词是否支持逐字样式（逐字时间戳）。供设置面板判断能否切逐字。</summary>
    public bool CurrentSupportsWord =>
        _lines.Count > 0 && _lines[_lineIndex >= 0 ? _lineIndex : 0].Timing == LyricTimingKind.Word;

    /// <summary>当用户请求切换到逐字但当前歌词不支持时触发，由上层弹提示并弹回。</summary>
    public event Action? WordStyleUnsupported;
    private IPointer? _dragPointer;
    private Window? _dragWindow;
    private PixelPoint _dragStartPointer;
    private PixelPoint _dragStartWindow;
    private TimeSpan? _pendingSeek;
    private bool _windowWasDragged;

    public string ModuleId { get; set; } = "view.lyric_panel";
    public bool IsActive { get; private set; }
    public event Action<TimeSpan>? SeekRequested;

    public LyricPanel()
    {
        InitializeComponent();

        AttachLineSelection(PreviousThirdText, -3);
        AttachLineSelection(PreviousPreviousText, -2);
        AttachLineSelection(PreviousText, -1);
        AttachLineSelection(NextText, 1);
        AttachLineSelection(NextNextText, 2);
        AttachLineSelection(NextNextNextText, 3);

        AddHandler(PointerMovedEvent, OnWindowDragPointerMoved, RoutingStrategies.Bubble, true);
        AddHandler(PointerReleasedEvent, OnWindowDragPointerReleased, RoutingStrategies.Bubble, true);

        var group = new TransformGroup();
        group.Children.Add(_scale);
        group.Children.Add(_translate);
        LineHost.RenderTransform = group;
        LineHost.Effect = _glow;

        ConfigureLineLayout(false);
        ShowPlain("等待歌词...");
    }

    public void SetFontSizes(double current, double next)
    {
        _currentSize = current;
        foreach (var tb in _blocks)
            tb.FontSize = current;
        PreviousThirdText.FontSize = next;
        PreviousPreviousText.FontSize = next;
        PreviousText.FontSize = next;
        NextText.FontSize = next;
        NextNextText.FontSize = next;
        NextNextNextText.FontSize = next;
        if (_lines.Count > 0 && _lineIndex >= 0) ShowLine(_lineIndex);
    }

    public void SetFontFamily(string familyName)
    {
        _fontFamily = string.IsNullOrWhiteSpace(familyName) || familyName == "Default"
            ? FontFamily.Default
            : new FontFamily(familyName);

        foreach (var tb in _blocks)
            tb.FontFamily = _fontFamily;
        PreviousThirdText.FontFamily = _fontFamily;
        PreviousPreviousText.FontFamily = _fontFamily;
        PreviousText.FontFamily = _fontFamily;
        NextText.FontFamily = _fontFamily;
        NextNextText.FontFamily = _fontFamily;
        NextNextNextText.FontFamily = _fontFamily;
        if (_lines.Count > 0 && _lineIndex >= 0) ShowLine(_lineIndex);
    }

    public void SetExpandedMode(bool expanded)
    {
        _expandedMode = expanded;
        ConfigureLineLayout(expanded);
        PreviousThirdText.IsVisible = expanded;
        PreviousPreviousText.IsVisible = expanded;
        PreviousText.IsVisible = true;
        NextNextText.IsVisible = expanded;
        NextNextNextText.IsVisible = expanded;
        if (_lineIndex >= 0 && _lines.Count > 0)
            ShowLine(_lineIndex);
    }

    public void SetSingleLineMode(bool singleLine)
    {
        if (_singleLineMode == singleLine) return;
        _singleLineMode = singleLine;

        if (_lineIndex >= 0 && _lines.Count > 0)
            ShowLine(_lineIndex);
        else
            NextText.IsVisible = !singleLine;
    }

    public bool ContainsLyricText(Point point)
    {
        Rect? bounds = GetLyricTextBounds();
        return bounds is { } textBounds && textBounds.Contains(point);
    }

    public Rect? GetLyricTextBounds()
    {
        if (!LineHost.IsVisible || LineWrap.Children.Count == 0)
            return null;

        Point? topLeft = LineHost.TranslatePoint(new Point(0, 0), this);
        Point? bottomRight = LineHost.TranslatePoint(
            new Point(LineHost.Bounds.Width, LineHost.Bounds.Height),
            this);
        if (topLeft is null || bottomRight is null)
            return null;

        double left = Math.Min(topLeft.Value.X, bottomRight.Value.X);
        double top = Math.Min(topLeft.Value.Y, bottomRight.Value.Y);
        double right = Math.Max(topLeft.Value.X, bottomRight.Value.X);
        double bottom = Math.Max(topLeft.Value.Y, bottomRight.Value.Y);
        return right > left && bottom > top
            ? new Rect(left, top, right - left, bottom - top)
            : null;
    }

    public void SetBounceIntensity(double intensity) =>
        _bounceIntensity = Math.Clamp(intensity, 0, 1);

    /// <summary>
    /// 设置用户偏好的歌词样式。若请求逐字但当前歌词不是逐字时间戳，
    /// 触发 WordStyleUnsupported，由上层提示并弹回整句。
    /// </summary>
    public void SetStylePreference(LyricStylePreference preference)
    {
        _preferredStyle = preference;

        bool wordAvailable = _lines.Count > 0 &&
                            _lines[_lineIndex >= 0 ? _lineIndex : 0].Timing == LyricTimingKind.Word;

        if (preference == LyricStylePreference.Word && !wordAvailable)
        {
            WordStyleUnsupported?.Invoke();
            _preferredStyle = LyricStylePreference.Auto;
        }

        ResolveActiveStyle();
        if (_lineIndex >= 0 && _lines.Count > 0) ShowLine(_lineIndex);
    }

    private void ResolveActiveStyle()
    {
        bool wordAvailable = _lines.Count > 0 &&
                            _lines[_lineIndex >= 0 ? _lineIndex : 0].Timing == LyricTimingKind.Word;

        _activeStyle = (_preferredStyle == LyricStylePreference.Word && wordAvailable)
            || (_preferredStyle == LyricStylePreference.Auto && wordAvailable)
            ? LyricRenderStyle.Word
            : LyricRenderStyle.Sentence;
    }

    public void SetWindowDragEnabled(bool enabled)
    {
        _windowDragEnabled = enabled;
        if (!enabled) CancelWindowDrag();
    }

    public void SetOutlineEnabled(bool enabled)
    {
        _outlineEnabled = enabled;
        _glow.OffsetX = 0;
        _glow.OffsetY = 0;
        _glow.BlurRadius = enabled ? TextOutlineBlurRadius : 8;
        _glow.Opacity = enabled ? 0.9 : 0.7;
        LineHost.Effect = enabled ? _glow : null;
    }

    public void SetBounceEnabled(bool enabled)
    {
        if (_bounceEnabled == enabled) return;
        _bounceEnabled = enabled;

        if (!enabled)
        {
            if (_effect.IsActive) _effect.OnDeactivate();
            ResetVisualState();
        }
        else if (IsActive)
        {
            _effect.OnActivate();
        }
    }

    public void ApplyStyle(Color color)
    {
        _foreground = new SolidColorBrush(color);
        _glow.Color = _outlineEnabled ||
                      (color.R * 0.299 + color.G * 0.587 + color.B * 0.114) > 150
            ? Colors.Black
            : Colors.White;
        PreviousThirdText.Foreground = _foreground;
        PreviousPreviousText.Foreground = _foreground;
        PreviousText.Foreground = _foreground;
        NextText.Foreground = _foreground;
        NextNextText.Foreground = _foreground;
        NextNextNextText.Foreground = _foreground;

        foreach (var tb in _blocks)
            tb.Foreground = _foreground;
    }

    public void SetLyrics(IReadOnlyList<LyricLine> lines)
    {
        _lines = lines ?? Array.Empty<LyricLine>();
        _lineIndex = -1;
        _activeSyllable = -2;

        if (_lines.Count == 0)
        {
            ShowPlain("等待歌词...");
            NextText.Text = string.Empty;
        }
        else
        {
            ShowLine(0);
        }
    }

    public void OnActivate()
    {
        if (IsActive) return;
        IsActive = true;
        if (_bounceEnabled) _effect.OnActivate();
    }

    public void OnDeactivate()
    {
        CancelWindowDrag();
        if (!IsActive) return;
        IsActive = false;
        if (_effect.IsActive) _effect.OnDeactivate();
        ResetVisualState();
    }

    public void OnDispose() => OnDeactivate();

    /// <summary>每一帧调用：定位当前行、更新逐字高亮、应用弹簧动效</summary>
    public void Tick(TimeSpan position, double deltaSeconds, double beatEnergy)
    {
        if (_lines.Count == 0) return;

        int idx = FindCurrentLineIndex(position);
        if (idx != _lineIndex) ShowLine(idx);

        UpdateHighlight(position);

        if (!_bounceEnabled || _bounceIntensity <= 0)
        {
            ResetVisualState();
            return;
        }

        var state = _effect.ComputeState(_lines[idx], true, position, beatEnergy, deltaSeconds);
        _translate.Y = state.OffsetY * _bounceIntensity;
        double scale = 1 + ((state.Scale - 1) * _bounceIntensity);
        _scale.ScaleX = scale;
        _scale.ScaleY = scale;
        LineHost.Opacity = state.Opacity;
        if (!_outlineEnabled)
            _glow.BlurRadius = 8 + ((state.GlowRadius - 8) * _bounceIntensity);
    }

    private int FindCurrentLineIndex(TimeSpan pos)
    {
        for (int i = 0; i < _lines.Count; i++)
        {
            if (pos >= _lines[i].StartTime && pos < _lines[i].EndTime)
                return i;
        }
        return pos >= _lines[^1].StartTime ? _lines.Count - 1 : 0;
    }

    private void ShowPlain(string text, TimeSpan? seekTime = null)
    {
        _blocks.Clear();
        LineWrap.Children.Clear();
        var tb = new TextBlock
        {
            Text = text,
            FontSize = _currentSize,
            FontFamily = _fontFamily,
            FontWeight = FontWeight.SemiBold,
            Foreground = _foreground,
            TextWrapping = TextWrapping.Wrap,
            TextAlignment = TextAlignment.Center
        };
        tb.Cursor = new Cursor(StandardCursorType.Hand);
        tb.PointerPressed += (_, e) => HandleLyricPointerPressed(seekTime, e);
        LineWrap.Children.Add(tb);
        PreviousThirdText.Text = string.Empty;
        PreviousPreviousText.Text = string.Empty;
        PreviousText.Text = string.Empty;
        NextText.Text = string.Empty;
        NextNextText.Text = string.Empty;
        NextNextNextText.Text = string.Empty;
        PreviousThirdText.IsVisible = false;
        PreviousPreviousText.IsVisible = false;
        PreviousText.IsVisible = false;
        NextText.IsVisible = !_singleLineMode;
        NextNextText.IsVisible = false;
        NextNextNextText.IsVisible = false;
    }

    private void ShowLine(int idx)
    {
        _lineIndex = idx;
        _activeSyllable = -2;
        var line = _lines[idx];

        _blocks.Clear();
        LineWrap.Children.Clear();

        if (line.Syllables is { Count: > 0 } syllables)
        {
            foreach (var s in syllables)
            {
                string trimmed = s.Text.TrimEnd();
                bool hadSpace = trimmed.Length != s.Text.Length;

                var tb = new TextBlock
                {
                    Text = trimmed,
                    FontSize = _currentSize,
                    FontFamily = _fontFamily,
                    FontWeight = FontWeight.SemiBold,
                    Foreground = _foreground,
                    Opacity = 0.45,
                    // TextBlock 会吞掉末尾空格，所以用右边距补回英文单词间隔
                    Margin = hadSpace ? new Thickness(0, 0, _currentSize * 0.28, 0) : new Thickness(0)
                };
                tb.Cursor = new Cursor(StandardCursorType.Hand);
                tb.PointerPressed += (_, e) => HandleLyricPointerPressed(s.StartTime, e);
                _blocks.Add(tb);
                LineWrap.Children.Add(tb);
            }
        }
        else
        {
            ShowPlain(line.Text, line.StartTime);
        }

        PreviousThirdText.Text = idx > 2 ? _lines[idx - 3].Text : string.Empty;
        PreviousPreviousText.Text = idx > 1 ? _lines[idx - 2].Text : string.Empty;
        PreviousText.Text = idx > 0 ? _lines[idx - 1].Text : string.Empty;
        NextText.Text = idx + 1 < _lines.Count ? _lines[idx + 1].Text : string.Empty;
        NextNextText.Text = idx + 2 < _lines.Count ? _lines[idx + 2].Text : string.Empty;
        NextNextNextText.Text = idx + 3 < _lines.Count ? _lines[idx + 3].Text : string.Empty;
        PreviousThirdText.IsVisible = _expandedMode && idx > 2;
        PreviousPreviousText.IsVisible = _expandedMode && idx > 1;
        PreviousText.IsVisible = !_singleLineMode && (_expandedMode || idx > 0);
        NextText.IsVisible = !_singleLineMode;
        NextNextText.IsVisible = _expandedMode && idx + 2 < _lines.Count;
        NextNextNextText.IsVisible = _expandedMode && idx + 3 < _lines.Count;
    }

    private void AttachLineSelection(TextBlock textBlock, int offset)
    {
        textBlock.Cursor = new Cursor(StandardCursorType.Hand);
        textBlock.PointerPressed += (_, e) =>
        {
            int targetIndex = _lineIndex + offset;
            TimeSpan? seekTime = targetIndex >= 0 && targetIndex < _lines.Count
                ? _lines[targetIndex].StartTime
                : null;
            HandleLyricPointerPressed(seekTime, e);
        };
    }

    private void HandleLyricPointerPressed(TimeSpan? seekTime, PointerPressedEventArgs e)
    {
        if (!e.GetCurrentPoint(this).Properties.IsLeftButtonPressed) return;

        if (!_windowDragEnabled || TopLevel.GetTopLevel(this) is not Window window)
        {
            if (seekTime.HasValue) SeekAt(seekTime.Value, e);
            return;
        }

        CancelWindowDrag();
        _dragPointer = e.Pointer;
        _dragWindow = window;
        _dragStartWindow = window.Position;
        _dragStartPointer = window.PointToScreen(e.GetPosition(window));
        _pendingSeek = seekTime;
        _windowWasDragged = false;
        e.Pointer.Capture(this);
        e.Handled = true;
    }

    private void OnWindowDragPointerMoved(object? sender, PointerEventArgs e)
    {
        if (_dragPointer != e.Pointer || _dragWindow is null) return;

        PixelPoint pointerPosition = _dragWindow.PointToScreen(e.GetPosition(_dragWindow));
        int deltaX = pointerPosition.X - _dragStartPointer.X;
        int deltaY = pointerPosition.Y - _dragStartPointer.Y;

        if (!_windowWasDragged && Math.Abs(deltaX) < 6 && Math.Abs(deltaY) < 6)
            return;

        _windowWasDragged = true;
        _dragWindow.Position = new PixelPoint(
            _dragStartWindow.X + deltaX,
            _dragStartWindow.Y + deltaY);
        e.Handled = true;
    }

    private void OnWindowDragPointerReleased(object? sender, PointerReleasedEventArgs e)
    {
        if (_dragPointer != e.Pointer) return;

        TimeSpan? seekTime = _windowWasDragged ? null : _pendingSeek;
        CancelWindowDrag();
        if (seekTime.HasValue) SeekRequested?.Invoke(seekTime.Value);
        e.Handled = true;
    }

    public void CancelWindowDrag()
    {
        _dragPointer?.Capture(null);
        _dragPointer = null;
        _dragWindow = null;
        _pendingSeek = null;
        _windowWasDragged = false;
    }

    private void SeekAt(TimeSpan position, PointerPressedEventArgs e)
    {
        if (!e.GetCurrentPoint(this).Properties.IsLeftButtonPressed) return;

        SeekRequested?.Invoke(position);
        e.Handled = true;
    }

    private void ResetVisualState()
    {
        _translate.Y = 0;
        _scale.ScaleX = 1;
        _scale.ScaleY = 1;
        LineHost.Opacity = 1;
        _glow.BlurRadius = _outlineEnabled ? TextOutlineBlurRadius : 8;
    }

    private void ConfigureLineLayout(bool expanded)
    {
        GridLength star(double value) => new(value, GridUnitType.Star);

        GridLength[] heights = expanded
            ? new[]
            {
                star(1.5), star(1), star(1), star(1), GridLength.Auto,
                star(1), star(1), star(1), star(1.5)
            }
            : new[]
            {
                star(2.5), new GridLength(0), new GridLength(0), star(1),
                GridLength.Auto, star(1), new GridLength(0), new GridLength(0), star(2.5)
            };

        for (int i = 0; i < heights.Length; i++)
            LinesGrid.RowDefinitions[i].Height = heights[i];

    }

    private void UpdateHighlight(TimeSpan pos)
    {
        if (_blocks.Count == 0 || _lineIndex < 0) return;

        var line = _lines[_lineIndex];
        var syllables = line.Syllables;
        if (syllables == null || syllables.Count != _blocks.Count) return;

        ResolveActiveStyle();

        // 整句渐入：无时间戳 / 句首时间戳 / 用户选整句。整句随演唱整体由暗到亮，
        // 不做逐字点亮，避免匀速逐字和真实唱速对不上。
        if (_activeStyle == LyricRenderStyle.Sentence)
        {
            double span = (line.EndTime - line.StartTime).TotalMilliseconds;
            double p = span > 0
                ? (pos - line.StartTime).TotalMilliseconds / span
                : 1.0;
            p = Math.Clamp(p, 0, 1);
            double opacity = 0.45 + 0.55 * p;
            foreach (var tb in _blocks)
                tb.Opacity = opacity;
            return;
        }

        int active = -1;
        for (int i = 0; i < syllables.Count; i++)
        {
            if (pos >= syllables[i].StartTime) active = i;
            else break;
        }

        if (active == _activeSyllable) return;
        _activeSyllable = active;

        for (int i = 0; i < _blocks.Count; i++)
            _blocks[i].Opacity = i <= active ? 1.0 : 0.45;
    }
}
