namespace DreamMusic.Shell;

internal static class Program
{
    [STAThread]
    public static void Main(string[] args)
    {
        ApplicationConfiguration.Initialize();
        Application.Run(new ShellWindow(args));
    }
}