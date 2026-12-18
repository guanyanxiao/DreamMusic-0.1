using Android.Media;
using Android.Media.Audiofx;
using DreamMusic.Core;

namespace DreamMusic.AndroidApp;

/// <summary>
/// Android 播放器：audiodec 解码 + AudioTrack 输出（mp3/flac/wav）。
/// 位置取自 AudioTrack.PlaybackHeadPosition（真正播出去的帧数），不是"已经解码到哪"，
/// 所以拖完进度条歌词不会领先。
/// 下列情况退回系统 MediaPlayer（原 AndroidAudioPlayer，行为不变）：
///   audiodec 认不出的格式（m4a/ogg/非 ADTS 的 aac）、拿不到总长度的 mp3、超过双声道的文件
///   （AudioTrack 的浮点输出只支持单声道与双声道）。
/// </summary>
public sealed class AudiodecAudioPlayer : IAudioPlayer, IAudioEqualizer
{
    private const int BufferMs = 250;

    /* 解码器与 AudioTrack 都不可并发使用：写入线程与 UI 的 seek 用一把锁串起来 */
    private readonly object _gate = new();

    private AudioDecoder? _decoder;
    private AudioTrack? _track;
    private Thread? _pump;
    private AndroidAudioPlayer? _fallback;
    private Equalizer? _equalizer;
    private bool _equalizerEnabled;
    private double[] _equalizerGainsDb = new double[10];
    private volatile bool _stopping;
    private volatile bool _wantPlay;
    private long _seekBase;
    private long _headAtFlush;

    public event EventHandler? Ended;

    public void Load(string localFilePath)
    {
        Release();

        AudioDecoder? decoder = null;
        try
        {
            decoder = AudioDecoder.OpenFile(localFilePath);
        }
        catch (AudioDecodeException)
        {
            // 落到 MediaPlayer
        }

        if (decoder == null || decoder.TotalFrames == null || decoder.Channels > 2)
        {
            decoder?.Dispose();
            _fallback = new AndroidAudioPlayer();
            _fallback.Ended += OnFallbackEnded;
            _fallback.Load(localFilePath);
            return;
        }

        _decoder = decoder;
        var channelMask = decoder.Channels == 1 ? ChannelOut.Mono : ChannelOut.Stereo;
        int minBuffer = AudioTrack.GetMinBufferSize(decoder.SampleRate, channelMask, Encoding.PcmFloat);
        int bufferBytes = Math.Max(minBuffer, decoder.SampleRate * decoder.Channels * sizeof(float) * BufferMs / 1000);

        var attributes = new AudioAttributes.Builder()
            .SetUsage(AudioUsageKind.Media)!
            .SetContentType(AudioContentType.Music)!
            .Build();
        var format = new AudioFormat.Builder()
            .SetEncoding(Encoding.PcmFloat)!
            .SetSampleRate(decoder.SampleRate)!
            .SetChannelMask(channelMask)!
            .Build();

        _track = new AudioTrack(attributes!, format!, bufferBytes, AudioTrackMode.Stream, 0);
        _seekBase = 0;
        _headAtFlush = 0;

        if (_equalizerEnabled) TrySetEqualizer(true, _equalizerGainsDb);

        _stopping = false;
        _pump = new Thread(Pump) { IsBackground = true, Name = "audiodec-pump" };
        _pump.Start();
    }

    /// <summary>写入线程：解码出来的 PCM 往 AudioTrack 里填，填满了就歇 5ms 再试。</summary>
    private void Pump()
    {
        var buffer = new float[8192 * 2];
        while (!_stopping)
        {
            if (!_wantPlay)
            {
                Thread.Sleep(5);
                continue;
            }

            lock (_gate)
            {
                if (_stopping) return;

                int read = _decoder!.ReadFloat(buffer);
                if (read == 0)
                {
                    DrainAndEnd();
                    return;
                }

                int offset = 0;
                while (offset < read && !_stopping)
                {
                    int written = _track!.Write(buffer, offset, read - offset, WriteMode.NonBlocking);
                    if (written > 0) offset += written;
                    else Thread.Sleep(5);
                }
            }
        }
    }

    /// <summary>解码到头后等缓冲区放完，再报"播完"，否则尾音会被切掉。</summary>
    private void DrainAndEnd()
    {
        while (!_stopping && PlayedFrames < _decoder!.Position) Thread.Sleep(20);
        if (_stopping) return;

        _wantPlay = false;
        _track?.Stop();
        Ended?.Invoke(this, EventArgs.Empty);
    }

    /// <summary>已经真正播出去的绝对帧数。</summary>
    private long PlayedFrames =>
        _track == null ? 0 : _seekBase + ((uint)_track.PlaybackHeadPosition - _headAtFlush);

    public void Play()
    {
        if (_fallback != null)
        {
            _fallback.Play();
            return;
        }

        if (_track == null) return;
        _wantPlay = true;
        _track.Play();
    }

    public void Pause()
    {
        if (_fallback != null)
        {
            _fallback.Pause();
            return;
        }

        _wantPlay = false;
        _track?.Pause();
    }

    public void Seek(TimeSpan position)
    {
        if (_fallback != null)
        {
            _fallback.Seek(position);
            return;
        }

        if (_decoder == null || _track == null) return;

        lock (_gate)
        {
            bool resume = _wantPlay;
            _wantPlay = false;

            _track.Pause();
            // flush 只在暂停状态下调，否则会把还没播的数据一起丢掉
            _track.Flush();

            long frame = (long)Math.Round(Math.Max(0, position.TotalSeconds) * _decoder.SampleRate);
            _seekBase = _decoder.Seek(frame);
            _headAtFlush = (uint)_track.PlaybackHeadPosition;

            if (!resume) return;
            _wantPlay = true;
            _track.Play();
        }
    }

    public TimeSpan Position
    {
        get
        {
            if (_fallback != null) return _fallback.Position;
            if (_decoder == null) return TimeSpan.Zero;
            return TimeSpan.FromSeconds(PlayedFrames / (double)_decoder.SampleRate);
        }
    }

    public TimeSpan Duration
    {
        get
        {
            if (_fallback != null) return _fallback.Duration;
            if (_decoder?.TotalFrames is not long frames) return TimeSpan.Zero;
            return TimeSpan.FromSeconds(frames / (double)_decoder.SampleRate);
        }
    }

    public bool IsPlaying => _fallback?.IsPlaying ?? _track?.PlayState == PlayState.Playing;

    public bool TrySetEqualizer(bool enabled, IReadOnlyList<double> bandGainsDb)
    {
        if (bandGainsDb.Count != AudioEqualizerPresets.FrequenciesHz.Count)
            return false;

        _equalizerEnabled = enabled;
        _equalizerGainsDb = AudioEqualizerPresets.NormalizeGains(bandGainsDb);

        if (_fallback != null) return _fallback.TrySetEqualizer(enabled, bandGainsDb);
        if (_track == null) return true;

        if (!enabled)
        {
            ReleaseEqualizer();
            return true;
        }

        try
        {
            _equalizer ??= new Equalizer(0, _track.AudioSessionId);
            short[] range = _equalizer.GetBandLevelRange()!;
            short bandCount = _equalizer.NumberOfBands;
            for (short band = 0; band < bandCount; band++)
            {
                double frequencyHz = _equalizer.GetCenterFreq(band) / 1000d;
                double gainDb = InterpolateGain(frequencyHz, _equalizerGainsDb);
                short level = (short)Math.Clamp(
                    Math.Round(gainDb * 100),
                    range[0],
                    range[1]);
                _equalizer.SetBandLevel(band, level);
            }

            _equalizer.SetEnabled(true);
            return true;
        }
        catch (Java.Lang.IllegalArgumentException)
        {
            ReleaseEqualizer();
            return false;
        }
        catch (Java.Lang.UnsupportedOperationException)
        {
            ReleaseEqualizer();
            return false;
        }
        catch (Java.Lang.IllegalStateException)
        {
            ReleaseEqualizer();
            return false;
        }
    }

    private static double InterpolateGain(double frequencyHz, IReadOnlyList<double> gainsDb)
    {
        IReadOnlyList<double> frequencies = AudioEqualizerPresets.FrequenciesHz;
        if (frequencyHz <= frequencies[0]) return gainsDb[0];
        if (frequencyHz >= frequencies[^1]) return gainsDb[^1];

        for (int i = 1; i < frequencies.Count; i++)
        {
            if (frequencyHz > frequencies[i]) continue;

            double lowerLog = Math.Log(frequencies[i - 1]);
            double upperLog = Math.Log(frequencies[i]);
            double position = (Math.Log(frequencyHz) - lowerLog) / (upperLog - lowerLog);
            return gainsDb[i - 1] + (gainsDb[i] - gainsDb[i - 1]) * position;
        }

        return 0;
    }

    private void ReleaseEqualizer()
    {
        if (_equalizer == null) return;
        _equalizer.Release();
        _equalizer.Dispose();
        _equalizer = null;
    }

    private void OnFallbackEnded(object? sender, EventArgs e) => Ended?.Invoke(this, EventArgs.Empty);

    private void Release()
    {
        _stopping = true;
        _wantPlay = false;

        if (_pump != null)
        {
            _pump.Join(1000);
            _pump = null;
        }

        if (_track != null)
        {
            lock (_gate)
            {
                try { _track.Stop(); } catch { /* 状态不对时 Stop 会抛异常，忽略 */ }
                ReleaseEqualizer();
                _track.Release();
                _track.Dispose();
                _track = null;
            }
        }

        _decoder?.Dispose();
        _decoder = null;

        if (_fallback != null)
        {
            _fallback.Ended -= OnFallbackEnded;
            _fallback.Dispose();
            _fallback = null;
        }
    }

    public void Dispose() => Release();
}
