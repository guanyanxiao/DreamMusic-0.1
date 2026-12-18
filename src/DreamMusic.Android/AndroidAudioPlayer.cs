using Android.Media;
using Android.Media.Audiofx;
using DreamMusic.Core;

namespace DreamMusic.AndroidApp;

/// <summary>Android 播放器：系统自带 MediaPlayer（支持 mp3 / flac / m4a / ogg / wav）</summary>
public sealed class AndroidAudioPlayer : IAudioPlayer, IAudioEqualizer
{
    private MediaPlayer? _mp;
    private Equalizer? _equalizer;
    private bool _equalizerEnabled;
    private double[] _equalizerGainsDb = new double[10];

    public event EventHandler? Ended;

    public void Load(string localFilePath)
    {
        Release();

        var mp = new MediaPlayer();
        mp.SetDataSource(localFilePath);
        mp.Prepare();
        mp.Completion += OnCompletion;
        _mp = mp;
        if (_equalizerEnabled)
            TrySetEqualizer(true, _equalizerGainsDb);
    }

    private void OnCompletion(object? sender, EventArgs e) => Ended?.Invoke(this, EventArgs.Empty);

    public void Play() => _mp?.Start();

    public void Pause()
    {
        if (_mp is { IsPlaying: true })
            _mp.Pause();
    }

    public void Seek(TimeSpan position)
    {
        if (_mp == null) return;
        int ms = (int)Math.Max(0, position.TotalMilliseconds);
        _mp.SeekTo(ms);
    }

    public TimeSpan Position => _mp == null ? TimeSpan.Zero : TimeSpan.FromMilliseconds(_mp.CurrentPosition);

    public TimeSpan Duration => _mp == null ? TimeSpan.Zero : TimeSpan.FromMilliseconds(_mp.Duration);

    public bool IsPlaying => _mp?.IsPlaying ?? false;

    public bool TrySetEqualizer(bool enabled, IReadOnlyList<double> bandGainsDb)
    {
        if (bandGainsDb.Count != AudioEqualizerPresets.FrequenciesHz.Count)
            return false;

        _equalizerEnabled = enabled;
        _equalizerGainsDb = AudioEqualizerPresets.NormalizeGains(bandGainsDb);
        if (_mp == null) return true;

        if (!enabled)
        {
            ReleaseEqualizer();
            return true;
        }

        try
        {
            _equalizer ??= new Equalizer(0, _mp.AudioSessionId);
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

    private void Release()
    {
        if (_mp == null) return;
        _mp.Completion -= OnCompletion;
        try { _mp.Stop(); } catch { /* 状态不对时 Stop 会抛异常，忽略 */ }
        ReleaseEqualizer();
        _mp.Release();
        _mp.Dispose();
        _mp = null;
    }

    public void Dispose() => Release();
}
