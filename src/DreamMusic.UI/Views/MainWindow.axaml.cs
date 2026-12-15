using Avalonia;
using Avalonia.Controls;
using Avalonia.Input;
using Avalonia.Interactivity;

namespace DreamMusic.Views;

public partial class MainWindow : Window
{
    private const double TitleBarRevealHeight = 8;
    private const double TitleBarHideOffset = 4;

    public MainWindow()
    {
        InitializeComponent();
        MinimizeWindowBtn.Click += (_, _) => WindowState = WindowState.Minimized;
        MaximizeWindowBtn.Click += (_, _) => ToggleMaximize();
        CloseWindowBtn.Click += (_, _) => HideToTray();
        TitleBarDragRegion.PointerPressed += OnTitleBarPointerPressed;
        PointerMoved += OnPointerMoved;
        PointerExited += OnPointerExited;
        Closing += (_, e) =>
        {
            if (App.IsExplicitExit)
                return;

            e.Cancel = true;
            HideToTray();
        };
        Closed += (_, _) => Root.Shutdown();
    }

    public void ShowFromTray()
    {
        if (WindowState == WindowState.Minimized)
            WindowState = WindowState.Normal;
        Show();
        Root.SetRenderingSuspended(false);
        Activate();
    }

    public void OpenSettingsFromTray()
    {
        ShowFromTray();
        Root.OpenSettingsFromTray();
    }

    private void HideToTray()
    {
        Root.SetRenderingSuspended(true);
        Hide();
    }

    private void OnPointerMoved(object? sender, PointerEventArgs e)
    {
        double pointerY = e.GetPosition(this).Y;
        if (!TitleBar.IsVisible && pointerY <= TitleBarRevealHeight)
        {
            SetTitleBarVisible(true);
        }
        else if (TitleBar.IsVisible &&
                 pointerY > TitleBar.Bounds.Height + TitleBarHideOffset)
        {
            SetTitleBarVisible(false);
        }
    }

    private void OnPointerExited(object? sender, PointerEventArgs e) =>
        SetTitleBarVisible(false);

    private void OnTitleBarPointerPressed(object? sender, PointerPressedEventArgs e)
    {
        if (!e.GetCurrentPoint(this).Properties.IsLeftButtonPressed)
            return;

        BeginMoveDrag(e);
    }

    private void SetTitleBarVisible(bool isVisible)
    {
        TitleBar.IsVisible = isVisible;
        MaximizeWindowBtn.Content = WindowState == WindowState.Maximized ? "❐" : "□";
    }

    private void ToggleMaximize()
    {
        WindowState = WindowState == WindowState.Maximized
            ? WindowState.Normal
            : WindowState.Maximized;
        MaximizeWindowBtn.Content = WindowState == WindowState.Maximized ? "❐" : "□";
    }

    // 最小化且没开悬浮歌词时，主界面暂停渲染循环（省 CPU/GPU）
    protected override void OnPropertyChanged(AvaloniaPropertyChangedEventArgs change)
    {
        base.OnPropertyChanged(change);
        if (change.Property == WindowStateProperty)
        {
            Root?.SetRenderingSuspended(WindowState == WindowState.Minimized);
            MaximizeWindowBtn.Content = WindowState == WindowState.Maximized ? "❐" : "□";
        }
    }
}
