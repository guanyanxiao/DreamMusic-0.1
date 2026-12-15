using System.Diagnostics;
using System.Drawing;
using System.Windows.Forms;
using Windows.Media;
using Windows.Storage.Streams;

namespace DreamMusic.Shell.Win;

/// <summary>
/// 系统媒体控制（SMTC）：把"梦之音乐"接进 Windows 自己的媒体面板。
///
/// 接上之后这些东西会自动认它：
///  · 键盘上的媒体键（播放/暂停/上一首/下一首）
///  · 音量键弹出来的左上角那块媒体卡片（封面 + 曲名 + 播放控制，用系统样式）
///  · 锁屏界面、蓝牙耳机 / 车机的 AVRCP 控制
///  · Win11 任务栏的媒体预览
///
/// 注意：它只"播报状态 + 收按键"，解码和出声仍然走 NAudio，不换播放引擎。
/// </summary>
internal sealed class MediaSession : IDisposable
{
    /// <summary>系统发来的指令：play / pause / next / prev / stop / seek。</summary>
    private readonly Action<string, long> _onCommand;
    private readonly Form _form;

    private SystemMediaTransportControls? _smtc;
    private string _metaKey = "";
    private long _lastTimelineTick;
    private bool _disposed;

    public bool IsActive => _smtc != null;

    public MediaSession(Form form, Action<string, long> onCommand)
    {
        _form = form;
        _onCommand = onCommand;
    }

    public void Init()
    {
        if (_disposed || _smtc != null) return;
        try
        {
            _smtc = SystemMediaTransportControlsInterop.GetForWindow(_form.Handle);
            _smtc.IsEnabled = true;
            _smtc.IsPlayEnabled = true;
            _smtc.IsPauseEnabled = true;
            _smtc.IsStopEnabled = true;
            _smtc.IsNextEnabled = true;
            _smtc.IsPreviousEnabled = true;
            _smtc.ShuffleEnabled = false;
            _smtc.AutoRepeatMode = MediaPlaybackAutoRepeatMode.None;
            _smtc.PlaybackStatus = MediaPlaybackStatus.Closed;
            _smtc.ButtonPressed += OnButtonPressed;
            _smtc.PlaybackPositionChangeRequested += OnSeekRequested;

            var up = _smtc.DisplayUpdater;
            up.Type = MediaPlaybackType.Music;
            up.AppMediaId = "DreamMusic";
            up.Update();

            Log("smtc: init ok");
        }
        catch (Exception ex)
        {
            _smtc = null;
            Log("smtc: init failed - " + ex.Message);
        }
    }

    private void OnButtonPressed(SystemMediaTransportControls sender,
        SystemMediaTransportControlsButtonPressedEventArgs args)
    {
        string cmd = args.Button switch
        {
            SystemMediaTransportControlsButton.Play => "play",
            SystemMediaTransportControlsButton.Pause => "pause",
            SystemMediaTransportControlsButton.Stop => "pause",
            SystemMediaTransportControlsButton.Next => "next",
            SystemMediaTransportControlsButton.Previous => "prev",
            _ => ""
        };
        if (cmd.Length == 0) return;
        Dispatch(cmd, 0);
    }

    private void OnSeekRequested(SystemMediaTransportControls sender,
        PlaybackPositionChangeRequestedEventArgs args)
    {
        Dispatch("seek", (long)args.RequestedPlaybackPosition.TotalMilliseconds);
    }

    /// <summary>WinRT 的回调在别的线程上，所有动作都回 UI 线程做，避免和播放器抢状态。</summary>
    private void Dispatch(string cmd, long value)
    {
        try
        {
            if (_form.IsDisposed) return;
            _form.BeginInvoke(new Action(() =>
            {
                try { _onCommand(cmd, value); } catch (Exception ex) { Log("smtc cmd " + cmd + ": " + ex.Message); }
            }));
        }
        catch { }
    }

    /// <summary>换歌时调：标题、歌手、专辑、封面（封面走同一份字节，不额外解码）。</summary>
    public void SetTrack(string title, string? artist, string? album, byte[]? cover)
    {
        if (_smtc == null) return;
        var key = $"{title}|{artist}|{album}|{cover?.Length ?? 0}";
        if (key == _metaKey) return;
        _metaKey = key;

        try
        {
            var up = _smtc.DisplayUpdater;
            up.Type = MediaPlaybackType.Music;
            up.MusicProperties.Title = title ?? "";
            up.MusicProperties.Artist = artist ?? "";
            up.MusicProperties.AlbumTitle = album ?? "";
            up.Thumbnail = cover is { Length: > 0 } ? MakeThumbnail(cover) : null;
            up.Update();
        }
        catch (Exception ex)
        {
            Log("smtc: set-track failed - " + ex.Message);
        }
    }

    /// <summary>播放状态和进度。进度最多每秒刷一次，刷太勤系统面板会跟着抖。</summary>
    public void SetPlayback(bool playing, int positionMs, int durationMs, bool force = false)
    {
        if (_smtc == null) return;
        try
        {
            _smtc.PlaybackStatus = playing ? MediaPlaybackStatus.Playing : MediaPlaybackStatus.Paused;
            _smtc.IsPlayEnabled = !playing;
            _smtc.IsPauseEnabled = playing;

            var now = Environment.TickCount64;
            if (!force && now - _lastTimelineTick < 1000) return;
            _lastTimelineTick = now;

            if (durationMs > 0)
            {
                var t = new SystemMediaTransportControlsTimelineProperties
                {
                    StartTime = TimeSpan.Zero,
                    MinSeekTime = TimeSpan.Zero,
                    Position = TimeSpan.FromMilliseconds(Math.Max(0, positionMs)),
                    MaxSeekTime = TimeSpan.FromMilliseconds(durationMs),
                    EndTime = TimeSpan.FromMilliseconds(durationMs)
                };
                _smtc.UpdateTimelineProperties(t);
            }
        }
        catch { }
    }

    public void SetStopped()
    {
        if (_smtc == null) return;
        try
        {
            _smtc.PlaybackStatus = MediaPlaybackStatus.Closed;
            _metaKey = "";
        }
        catch { }
    }

    private static RandomAccessStreamReference? MakeThumbnail(byte[] bytes)
    {
        try
        {
            var ms = new InMemoryRandomAccessStream();
            using (var w = new DataWriter(ms.GetOutputStreamAt(0)))
            {
                w.WriteBytes(bytes);
                w.StoreAsync().AsTask().GetAwaiter().GetResult();
                w.FlushAsync().AsTask().GetAwaiter().GetResult();
                w.DetachStream();
            }
            ms.Seek(0);
            return RandomAccessStreamReference.CreateFromStream(ms);
        }
        catch (Exception ex)
        {
            Log("smtc: thumbnail failed - " + ex.Message);
            return null;
        }
    }

    private static void Log(string s)
    {
        try
        {
            System.IO.File.AppendAllText(
                System.IO.Path.Combine(System.IO.Path.GetTempPath(), "dm-shell.log"),
                $"{DateTime.Now:HH:mm:ss.fff} {s}{Environment.NewLine}");
        }
        catch { }
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        try
        {
            if (_smtc != null)
            {
                _smtc.ButtonPressed -= OnButtonPressed;
                _smtc.PlaybackPositionChangeRequested -= OnSeekRequested;
                _smtc.PlaybackStatus = MediaPlaybackStatus.Closed;
                _smtc.IsEnabled = false;
            }
        }
        catch { }
        _smtc = null;
    }
}