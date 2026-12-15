using DreamMusic.Shell.Win;

namespace DreamMusic.Shell;

internal static class Program
{
    [STAThread]
    public static void Main(string[] args)
    {
        // 先立个身份，任务栏才会把它当成一个独立应用，而不是"某个进程"
        ShellIntegration.SetAumid();

        // 已经有一个在跑：把这次带的文件递过去，自己退出（默认播放器必须这样）
        var single = SingleInstance.TryAcquire(args);
        if (single == null) return;

        ApplicationConfiguration.Initialize();
        Application.Run(new ShellWindow(args, single));
    }
}