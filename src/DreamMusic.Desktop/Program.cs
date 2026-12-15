using Avalonia;

namespace DreamMusic.Desktop;

internal static class Program
{
    [STAThread]
    public static void Main(string[] args)
    {
        // 告诉共用界面：电脑端用 NAudio 播放
        App.PlayerFactory = () => new NAudioPlayer();
        App.WindowBackdropController = new WindowsWindowBackdropController();
        App.WindowInputController = new WindowsWindowInputController();
        App.SystemAudioSpectrumSourceFactory = () => new WasapiLoopbackSpectrumSource();
        BuildAvaloniaApp().StartWithClassicDesktopLifetime(args);
    }

    public static AppBuilder BuildAvaloniaApp()
        => AppBuilder.Configure<App>()
            .UsePlatformDetect()
            .LogToTrace();
}
