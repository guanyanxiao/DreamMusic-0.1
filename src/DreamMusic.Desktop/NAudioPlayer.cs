using DreamMusic.Core;
using NAudio.Wave;
using NAudio.Wave.SampleProviders;

namespace DreamMusic.Desktop;

/// <summary>
/// Windows 播放器：NAudio。mp3/wav 走内置解码，m4a/aac/flac 走 Windows 自带的 Media Foundation。
/// （ogg 需要额外解码器，Windows 默认不支持。）
///
/// 输出链：
///   解码 → 10 段均衡 → 变速(可选) → 移调/保音补偿(可选) → 频谱取样 → WaveOut
/// 变速与移调这两级只在真的需要用的时候才插进去，1× / 0 半音时链路和原来完全一致，
/// 不给正常播放平白加一层延迟。
/// </summary>
public sealed class NAudioPlayer : IAudioPlayer, IAudioSpectrumSource, IAudioEnergyAnalyzer,
    IAudioEqualizer, IAudioDiagnosticsAnalyzer
{
    private const int LatencyMs = 120;
    private const int SpectrumFftSize = 4096;

    private AudioFileReader? _reader;
    private WaveOutEvent? _out;
    private GraphicEqualizerSampleProvider? _equalizer;
    private SpeedSampleProvider? _speed;
    private TimeStretchSampleProvider? _stretch;
    private SpectrumTapSampleProvider? _spectrumTap;
    private AudioSpectrumAnalyzer? _spectrumAnalyzer;
    private float[]? _spectrumWindow;
    private bool _equalizerEnabled;
    private double[] _equalizerGainsDb = new double[10];
    private bool _spectrumEnabled;
    private float _volume = 1f;
    private float _rate = 1f;
    private bool _keepPitch = true;
    private int _semitones;
    private bool _disposing;

    public event EventHandler? Ended;

    public void Load(string localFilePath)
    {
        Release();
        _disposing = false;

        _reader = new AudioFileReader(localFilePath);
        BuildOutput(restore: false);
    }

    /// <summary>移调带来的音高倍数（不含变速影响）。</summary>
    private double PitchRatio() => Math.Pow(2, _semitones / 12.0);

    /// <summary>重采样比：保音时只承担移调，不保音时把速度也算进去（速度会带跑音高）。</summary>
    private double ResampleFor() => _keepPitch ? PitchRatio() : PitchRatio() * _rate;

    /// <summary>时间拉伸比（输出时长 ÷ 输入时长）。</summary>
    private double StretchFor() => ResampleFor() / _rate;

    /// <summary>
    /// 按当前参数重新搭输出链。restore=true 时记住播放位置与是否在播，搭完接上，
    /// 用户调速度只会听到极短的一个断点，不会跳回开头。
    /// </summary>
    private void BuildOutput(bool restore)
    {
        var pos = _reader?.CurrentTime ?? TimeSpan.Zero;
        var playing = _out?.PlaybackState == PlaybackState.Playing;

        if (_out != null)
        {
            _out.PlaybackStopped -= OnPlaybackStopped;
            _out.Dispose();
            _out = null;
        }
        _spectrumTap = null;
        _speed = null;
        _stretch = null;

        if (_reader == null) return;

        ISampleProvider chain = _reader;

        // 单声道补成双声道、5.1/7.1 并成双声道：waveOut 认不了多声道格式，
        // 不并的话那首会直接抛 WaveBadFormat，整首放不出来
        if (_reader.WaveFormat.Channels == 1)
            chain = new MonoToStereoSampleProvider(chain);
        else if (_reader.WaveFormat.Channels > 2)
            chain = new DownmixSampleProvider(chain);

        bool needSpeed = Math.Abs(_rate - 1f) > 0.001f;
        double pitch = PitchRatio();
        bool needPitch = Math.Abs(pitch - 1.0) > 0.001;

        if (needSpeed || needPitch)
        {
            // 192k/96k 的高清源直接灌进 EQ + 变速链，CPU 顶不住会欠载，
            // 表现就是"设 1.5 倍只快 1.2 倍"。变速/移调时先降到 48k，
            // EQ 也跟着在 48k 上跑（开销省四倍）；1× 原速仍走原始采样率。
            if (_reader.WaveFormat.SampleRate > 48000)
                chain = new WdlResamplingSampleProvider(chain, 48000);
        }

        var eq = new GraphicEqualizerSampleProvider(chain);
        eq.Configure(_equalizerEnabled, _equalizerGainsDb);
        _equalizer = eq;
        chain = eq;

        if (needSpeed || needPitch)
        {
            // 两级配合：
            //   重采样比 rs 决定音高倍数，时间拉伸比 st 决定时长；
            //   时长 = 源 × st ÷ rs = 源 ÷ rate（移调不动时长，只动音高）
            double rs = ResampleFor();
            double st = StretchFor();

            if (Math.Abs(st - 1.0) > 0.002)
            {
                _stretch = new TimeStretchSampleProvider(chain) { Stretch = st };
                chain = _stretch;
            }
            if (Math.Abs(rs - 1.0) > 0.002)
            {
                _speed = new SpeedSampleProvider(chain) { Rate = (float)rs };
                chain = _speed;
            }
        }

        _spectrumTap = new SpectrumTapSampleProvider(chain);
        if (_spectrumEnabled)
        {
            _spectrumWindow ??= new float[SpectrumFftSize];
            _spectrumAnalyzer ??= new AudioSpectrumAnalyzer(SpectrumFftSize);
            _spectrumTap.SetEnabled(true);
        }

        _out = new WaveOutEvent { DesiredLatency = LatencyMs, Volume = _volume };
        _out.Init(_spectrumTap);
        _out.PlaybackStopped += OnPlaybackStopped;

        if (!restore) return;

        try
        {
            _reader.CurrentTime = pos > _reader.TotalTime ? TimeSpan.Zero : pos;
        }
        catch { }
        if (playing) _out.Play();
    }

    /// <summary>0.5 ~ 2.0 倍速。改动会重建输出链（约一次 100ms 的接缝）。</summary>
    public void SetPlaybackRate(float rate)
    {
        rate = Math.Clamp(rate, 0.5f, 2f);
        if (Math.Abs(rate - _rate) < 0.0005f) return;
        _rate = rate;

        // 拉伸级还在：改参数就行，不用重搭链、听不到断点
        if (_stretch != null)
        {
            _stretch.Stretch = StretchFor();
            if (_speed != null) _speed.Rate = (float)ResampleFor();
            return;
        }

        // 只有重采样级：直接改步进
        if (_speed != null)
        {
            _speed.Rate = (float)ResampleFor();
            return;
        }

        BuildOutput(restore: true);
    }

    public void SetKeepPitch(bool keep)
    {
        if (_keepPitch == keep) return;
        _keepPitch = keep;
        BuildOutput(restore: true);
    }

    /// <summary>移调，单位半音，-12 ~ +12。</summary>
    public void SetSemitones(int semitones)
    {
        semitones = Math.Clamp(semitones, -12, 12);
        if (_semitones == semitones) return;
        _semitones = semitones;
        BuildOutput(restore: true);
    }

    public void SetSpectrumEnabled(bool enabled)
    {
        _spectrumEnabled = enabled;
        if (_spectrumTap == null) return;

        if (enabled)
        {
            _spectrumWindow ??= new float[SpectrumFftSize];
            _spectrumAnalyzer ??= new AudioSpectrumAnalyzer(SpectrumFftSize);
            _spectrumTap.SetEnabled(true);
            return;
        }

        _spectrumTap.SetEnabled(false);
        _spectrumWindow = null;
        _spectrumAnalyzer = null;
    }

    public bool TryGetSpectrum(Span<float> bands)
    {
        if (bands.Length < IAudioSpectrumSource.BandCount ||
            bands.Length > IAudioSpectrumSource.MaxBandCount ||
            _spectrumWindow == null ||
            _spectrumAnalyzer == null ||
            _spectrumTap?.CopyLatest(_spectrumWindow) != true)
            return false;

        _spectrumAnalyzer.CalculateBands(
            _spectrumWindow,
            bands,
            _reader?.WaveFormat.SampleRate ?? 44100);
        return true;
    }

    public Task<AudioEnergyProfile> AnalyzeEnergyAsync(
        string localFilePath,
        CancellationToken ct = default)
    {
        return Task.Run(() => NAudioEnergyAnalyzer.Analyze(localFilePath, ct), ct);
    }

    public bool TrySetEqualizer(bool enabled, IReadOnlyList<double> bandGainsDb)
    {
        if (bandGainsDb.Count != AudioEqualizerPresets.FrequenciesHz.Count)
            return false;

        _equalizerEnabled = enabled;
        _equalizerGainsDb = AudioEqualizerPresets.NormalizeGains(bandGainsDb);
        _equalizer?.Configure(_equalizerEnabled, _equalizerGainsDb);
        return true;
    }

    public Task<AudioDiagnosticReport> AnalyzeAsync(
        string localFilePath,
        CancellationToken ct = default)
    {
        return Task.Run(() => NAudioAudioDiagnosticsAnalyzer.Analyze(localFilePath, ct), ct);
    }

    private void OnPlaybackStopped(object? sender, StoppedEventArgs e)
    {
        // Pause() 不会触发这个事件；只有播到结尾或出错才会
        if (_disposing || _reader == null) return;
        if (_reader.CurrentTime >= _reader.TotalTime - TimeSpan.FromMilliseconds(300))
            Ended?.Invoke(this, EventArgs.Empty);
    }

    public void Play()
    {
        if (_reader == null || _out == null) return;
        if (_reader.Position >= _reader.Length) _reader.Position = 0;
        _out.Play();
    }

    public void Pause() => _out?.Pause();

    public void Seek(TimeSpan position)
    {
        if (_reader == null) return;
        if (position < TimeSpan.Zero) position = TimeSpan.Zero;
        if (position > _reader.TotalTime) position = _reader.TotalTime;
        _reader.CurrentTime = position;
    }

    // 音频缓冲会提前读取一小段，减去延迟让歌词与听到的声音对齐
    public TimeSpan Position
    {
        get
        {
            if (_reader == null) return TimeSpan.Zero;
            var t = _reader.CurrentTime - TimeSpan.FromMilliseconds(LatencyMs);
            return t < TimeSpan.Zero ? TimeSpan.Zero : t;
        }
    }

    public TimeSpan Duration => _reader?.TotalTime ?? TimeSpan.Zero;

    public bool IsPlaying => _out?.PlaybackState == PlaybackState.Playing;

    /// <summary>0~1 线性音量。WebView 宿主与桌面端共用。</summary>
    public float Volume
    {
        get => _out?.Volume ?? _volume;
        set
        {
            _volume = Math.Clamp(value, 0f, 1f);
            if (_out == null) return;
            _out.Volume = _volume;
        }
    }

    private void Release()
    {
        _disposing = true;
        _spectrumTap?.SetEnabled(false);
        _spectrumTap = null;
        _speed = null;
        _stretch = null;
        _equalizer = null;
        _spectrumWindow = null;
        _spectrumAnalyzer = null;
        if (_out != null)
        {
            _out.PlaybackStopped -= OnPlaybackStopped;
            _out.Dispose();
            _out = null;
        }
        _reader?.Dispose();
        _reader = null;
    }

    public void Dispose() => Release();
}