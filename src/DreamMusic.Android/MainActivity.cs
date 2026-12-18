using Android.App;
using Android.Content.PM;
using Avalonia;
using Avalonia.Android;

namespace DreamMusic.AndroidApp;

[Activity(
    Label = "梦之音乐",
    Theme = "@style/MyTheme.NoActionBar",
    Icon = "@drawable/icon",
    MainLauncher = true,
    ConfigurationChanges = ConfigChanges.Orientation | ConfigChanges.ScreenSize | ConfigChanges.UiMode
                           | ConfigChanges.ScreenLayout | ConfigChanges.SmallestScreenSize | ConfigChanges.Density)]
public class MainActivity : AvaloniaMainActivity<App>
{
    protected override AppBuilder CustomizeAppBuilder(AppBuilder builder)
    {
        // 告诉共用界面：手机端用 Android MediaPlayer 播放
        App.PlayerFactory = () => new AudiodecAudioPlayer();
        return base.CustomizeAppBuilder(builder);
    }

    // 切到后台 / 弹出文件选择器时：播放器暂停并停掉渲染循环（不常驻后台）
    protected override void OnPause()
    {
        base.OnPause();
        App.RaiseSuspend();
    }
}
