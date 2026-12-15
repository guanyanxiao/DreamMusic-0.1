using DreamMusic.Core;

namespace DreamMusic.Modules;

public sealed class SpringBounceLyricEffect : ILyricInteractionEffect
{
    public string ModuleId => "effect.spring_bounce";
    public string EffectName => "弹簧平滑 + 节奏跳动";
    public bool IsActive { get; private set; }

    private double _currentOffsetY;
    private double _velocityY;
    private double _currentScale = 1.0;

    public void OnActivate()
    {
        IsActive = true;
        _currentOffsetY = 0;
        _velocityY = 0;
        _currentScale = 1.0;
    }

    public void OnDeactivate()
    {
        IsActive = false;
        _velocityY = 0;
    }

    public void OnDispose() => IsActive = false;

    public LyricVisualState ComputeState(
        LyricLine line,
        bool isCurrentLine,
        TimeSpan currentPosition,
        double beatEnergy,
        double deltaSeconds)
    {
        double dt = Math.Clamp(deltaSeconds, 0.001, 0.05);
        double targetOffsetY = isCurrentLine ? -4.0 - (beatEnergy * 8.0) : 0.0;
        double targetScale = isCurrentLine ? 1.08 + (beatEnergy * 0.06) : 0.96;

        const double stiffness = 190.0;
        const double damping = 22.0;

        double force = (targetOffsetY - _currentOffsetY) * stiffness - _velocityY * damping;
        _velocityY += force * dt;
        _currentOffsetY += _velocityY * dt;

        _currentScale += (targetScale - _currentScale) * Math.Min(1.0, dt * 16.0);

        double opacity = isCurrentLine ? 1.0 : 0.52;
        double glow = isCurrentLine ? 8.0 + (beatEnergy * 14.0) : 0.0;

        return new LyricVisualState(_currentOffsetY, _currentScale, opacity, glow);
    }
}
