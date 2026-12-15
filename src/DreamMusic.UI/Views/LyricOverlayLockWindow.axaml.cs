using Avalonia.Controls;
using Avalonia.Media;

namespace DreamMusic.Views;

public partial class LyricOverlayLockWindow : Window
{
    public event Action? UnlockRequested;

    public LyricOverlayLockWindow()
    {
        InitializeComponent();
        Background = Brushes.Transparent;
        TransparencyLevelHint = new[] { WindowTransparencyLevel.Transparent };
        TransparencyBackgroundFallback = Brushes.Transparent;
        Opened += (_, _) =>
        {
            if (TryGetPlatformHandle() is { } handle)
                App.WindowBackdropController?.TryClearSystemBackdrop(handle.Handle);
        };
    }

    private void UnlockButton_Click(object? sender, Avalonia.Interactivity.RoutedEventArgs e) =>
        UnlockRequested?.Invoke();
}
