using Avalonia;
using Avalonia.Controls;
using Avalonia.Media;
using DreamMusic.Core;

namespace DreamMusic.Views;

internal sealed class InlineSpectrumView : Control
{
    private float[] _levels = Array.Empty<float>();
    private IBrush _brush = Brushes.DeepPink;
    private SpectrumPlacement _placement;
    private SpectrumDirection _direction;
    private double _barWidth = 3;
    private double _barLength = 100;
    private double _spacing = 3;
    private int _offsetX;
    private int _offsetY;

    public void Configure(
        SpectrumPlacement placement,
        SpectrumDirection direction,
        double barWidth,
        double barLength,
        double spacing,
        int offsetX,
        int offsetY,
        Color color,
        int barCount)
    {
        _placement = placement;
        _direction = direction;
        _barWidth = Math.Clamp(barWidth, 1, 12);
        _barLength = Math.Clamp(barLength, 20, 300);
        _spacing = Math.Clamp(spacing, 0, 12);
        _offsetX = offsetX;
        _offsetY = offsetY;
        _brush = new SolidColorBrush(color);
        if (_levels.Length != barCount)
            _levels = new float[Math.Clamp(barCount, 32, IAudioSpectrumSource.MaxBandCount)];
        InvalidateVisual();
    }

    public void SetSpectrum(ReadOnlySpan<float> bands, double elapsedSeconds)
    {
        if (_levels.Length == 0)
            return;

        double rise = 1 - Math.Exp(-Math.Max(0.001, elapsedSeconds) * 18);
        float fall = (float)(elapsedSeconds * 1.8);
        for (int i = 0; i < _levels.Length; i++)
        {
            float target = i < bands.Length ? Math.Clamp(bands[i], 0, 1) : 0;
            _levels[i] = target > _levels[i]
                ? (float)(_levels[i] + (target - _levels[i]) * rise)
                : Math.Max(target, _levels[i] - fall);
        }

        InvalidateVisual();
    }

    public override void Render(DrawingContext context)
    {
        base.Render(context);
        if (_levels.Length == 0)
            return;

        bool horizontal = _placement is SpectrumPlacement.Bottom or SpectrumPlacement.Top;
        double axisLength = horizontal ? Bounds.Width : Bounds.Height;
        if (axisLength <= 0)
            return;

        double stride = _barWidth + _spacing;
        if (stride * _levels.Length > axisLength)
            stride = axisLength / _levels.Length;
        double width = Math.Min(_barWidth, stride);
        double gap = Math.Max(0, stride - width);
        double thickness = horizontal ? Bounds.Height : Bounds.Width;
        double maximumLength = Math.Min(_barLength, thickness);

        using (context.PushClip(new Rect(Bounds.Size)))
        {
            for (int i = 0; i < _levels.Length; i++)
            {
                int sourceIndex = _direction switch
                {
                    SpectrumDirection.Reverse => _levels.Length - i - 1,
                    SpectrumDirection.Symmetric => Math.Min(i, _levels.Length - i - 1),
                    _ => i
                };
                double length = Math.Max(1, _levels[sourceIndex] * maximumLength);
                double axisPosition = i * (width + gap) + (horizontal ? _offsetX : _offsetY);
                double baselineOffset = horizontal ? _offsetY : _offsetX;
                Rect rect = _placement switch
                {
                    SpectrumPlacement.Bottom =>
                        new Rect(axisPosition, thickness + baselineOffset - length, width, length),
                    SpectrumPlacement.Top =>
                        new Rect(axisPosition, baselineOffset, width, length),
                    SpectrumPlacement.Left =>
                        new Rect(baselineOffset, axisPosition, length, width),
                    SpectrumPlacement.Right =>
                        new Rect(thickness + baselineOffset - length, axisPosition, length, width),
                    _ => default
                };
                context.FillRectangle(_brush, rect);
            }
        }
    }
}
