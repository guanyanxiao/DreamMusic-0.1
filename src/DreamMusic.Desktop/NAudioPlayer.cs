using DreamMusic.Core;
using NAudio.Wave;
using NAudio.Wave.SampleProviders;

namespace DreamMusic.Desktop;

/// <summary>
/// Windows 播放器：NAudio 输出链。解码走 SeekableAudioReader：
/// flac → CSCore、mp3 → NLayer（样本级/帧级精确 seek），wav/其他 → AudioFileReader。
/// 不再让 flac/mp3 经 Windows Media Foundation——本机 MF 的 seek 返回成功却落偏，
/// 是续播/跳转后声画错开的根因。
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

    private SeekableAudioReader? _reader;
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
    /* 播放意图：Play/Pause 明确记下来。设备刚重建那几十毫秒里 PlaybackState 还读不到 Playing，
       拿它当"要不要继续放"的依据，跳转就会把声音留在原地不动。 */
    private bool _wantPlay;

    public event EventHandler? Ended;

    public void Load(string localFilePath)
    {
        Release();
        _disposing = false;

        _reader = new SeekableAudioReader(localFilePath);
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
        var playing = _wantPlay;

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
        // 新设备的位置计数从 0 起，基准跟着重设（restore 时下面会按恢复点再校准一次）
        ResetDeviceCounter();
        ResetPositionBase(TimeSpan.Zero, fresh: true);

        if (!restore) return;

        try
        {
            _reader.CurrentTime = pos > _reader.TotalTime ? TimeSpan.Zero : pos;
        }
        catch { }
        ResetPositionBase(_reader.CurrentTime, fresh: true);
        if (playing) _out.Play();
    }

    /// <summary>当前倍速，页面拿它把位置往前推算（两次状态推送之间不卡）</summary>
    public float Rate => _rate;

    /// <summary>调试用：文件读指针位置（比真正放出来的声音超前一个缓冲）。</summary>
    public int DebugReadMs => (int)(_reader?.CurrentTime.TotalMilliseconds ?? 0);

    /// <summary>调试用：声卡已经播出去的字节数。</summary>
    public long DebugDeviceBytes => DeviceBytes();

    /// <summary>调试用：位置基准（字节）与它对应的源时间，用来核对 pos 有没有系统性偏差。</summary>
    public long DebugBaseBytes => _posBaseBytes;
    public int DebugBaseMs => (int)_posBaseTime.TotalMilliseconds;

    /// <summary>0.5 ~ 2.0 倍速。改动会重建输出链（约一次 100ms 的接缝）。</summary>
    public void SetPlaybackRate(float rate)
    {
        rate = Math.Clamp(rate, 0.5f, 2f);
        if (Math.Abs(rate - _rate) < 0.0005f) return;
        var cur = Position;      // 用旧倍速算出来的当前位置，改完倍速要接着它往下走
        _rate = rate;

        // 拉伸级还在：改参数就行，不用重搭链、听不到断点
        if (_stretch != null)
        {
            _stretch.Stretch = StretchFor();
            if (_speed != null) _speed.Rate = (float)ResampleFor();
            ResetPositionBase(cur);
            return;
        }

        // 只有重采样级：直接改步进
        if (_speed != null)
        {
            _speed.Rate = (float)ResampleFor();
            ResetPositionBase(cur);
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
        /* 判"放完了"不能只拿读指针和总时长比：实测 AudioFileReader 报的总时长和真正能解的样本数差着
           1~3 秒（跳转后更明显），设备会在离总时长还有两秒的地方停下来，于是这里不认结束、
           Ended 不发、播放器原地每 5 秒重试一次——进度条卡在 99%、声音早就没了、也不切下一首。
           源真的返回 0 才是结束。 */
        if (e.Exception == null &&
            (_spectrumTap?.SourceEnded == true ||
             _reader.CurrentTime >= _reader.TotalTime - TimeSpan.FromMilliseconds(300)))
            Ended?.Invoke(this, EventArgs.Empty);
    }

    public void Play()
    {
        if (_reader == null || _out == null) return;
        _wantPlay = true;
        if (_reader.Position >= _reader.Length)
        {
            /* 播完之后再按播放：读指针回卷到 0，但设备没重建、字节计数还在涨。
               不在这里重钉基准，位置就是「0 + 累计字节」，直接越界被钳到曲末，
               进度条卡在 3:49、歌词停最后一句——看着像彻底失步。 */
            _reader.Position = 0;
            ResetPositionBase(TimeSpan.Zero);
        }
        _out.Play();
    }

    public void Pause()
    {
        _wantPlay = false;
        _out?.Pause();
    }

    /// <summary>
    /// 设备假死时的原地重试：再叫一次 Play。抓到的失效大多是"设备建出来了但没放出声"，
    /// 这一下就能接上，不必重建整条链。
    /// </summary>
    public bool RetryPlay()
    {
        if (_out == null) return false;
        try { _out.Play(); } catch { return false; }
        return _out.PlaybackState == PlaybackState.Playing;
    }

    /// <summary>彻底放弃这次播放：停设备、清掉播放意图，界面才不会再显示"还在播"。</summary>
    public void AbortPlayback()
    {
        _wantPlay = false;
        try { _out?.Stop(); } catch { }
    }

    /// <summary>接口版本：不重建输出链，够用于普通跳转。</summary>
    public void Seek(TimeSpan position) => Seek(position, false);

    /// <summary>
    /// 跳到指定位置。<paramref name="flush"/> = true 时把设备里还没播完的旧声音整条扔掉、
    /// 原地重建输出链：不这么做的话，WaveOut 的缓冲队列里还压着上百毫秒"跳转前"的
    /// 音频，声音会先照旧唱一段再跳，而位置已经报成新值——跳过去就"声画对不上"。
    /// 拖动中间的连续跳转不必每次重建（会碎），只发 flush 的那一下（松手/单击）。
    /// </summary>
    public void Seek(TimeSpan position, bool flush)
    {
        if (_reader == null) return;
        if (position < TimeSpan.Zero) position = TimeSpan.Zero;
        if (position > _reader.TotalTime) position = _reader.TotalTime;
        _reader.CurrentTime = position;
        /* 用解码器真正落到的时间做基准：VBR MP3 会被对齐到帧边界，
           拿请求值当基准，位置就和声音差几十毫秒。 */
        var actual = _reader.CurrentTime;

        if (flush && _out != null)
        {
            var playing = _wantPlay;
            BuildOutput(restore: false);
            /* 顺序不能反：先钉基准（此刻设备一帧都还没播，字节数≈0），再放声。
               反过来先 Play 再取基准，Play 之后已经吐出去的那几十毫秒会被当成起点
               减掉，位置就永远比声音少那几十毫秒——听着就是跳完之后歌词一直慢半拍。 */
            ResetPositionBase(actual, fresh: true);
            if (playing) _out?.Play();
            return;
        }

        ResetPositionBase(actual);
    }

    // ---------------- 播放位置 ----------------
    //
    // 以前是「_reader.CurrentTime - 120ms 常数」。CurrentTime 只是"文件读到哪了"，
    // 而 WaveOut 的缓冲里还压着上百毫秒没出声的数据，两者差多少取决于缓冲和驱动，
    // 拍一个 120ms 的常数必然对不上——歌词要么一直超前一点，要么一直落后一点，
    // 变速时这个差值还会被放大。所以改成问设备自己要：waveOutGetPosition 报的是
    // "已经真正播出去的字节数"，拿它除以输出字节率就是实实在在放出去的时长，
    // 再乘上播放倍速换回源时间，跟声音严丝合缝。
    private long _posBaseBytes;
    private TimeSpan _posBaseTime;
    private bool _posBaseValid;

    /* waveOutGetPosition 报的是 32 位字节数：48k 立体声约 384000 B/s，连放 3.1 小时就归零一次。
       归零那一下 (现在 - 基准) 会变成巨大负数，位置永远钉在基准上不动。 */
    private long _devWraps;
    private long _devLast;

    private long DeviceBytes()
    {
        long raw;
        try { raw = _out?.GetPosition() ?? 0L; }
        catch { return _devWraps + _devLast; }
        if (raw < 0) raw = 0;
        if (raw < _devLast) _devWraps += 0x100000000L;
        _devLast = raw;
        return _devWraps + raw;
    }

    /// <summary>换新设备：回卷计数归零，新设备的字节计数从 0 起。</summary>
    private void ResetDeviceCounter()
    {
        _devWraps = 0;
        _devLast = 0;
    }

    private void ResetPositionBase(TimeSpan t, bool fresh = false)
    {
        /* fresh = 设备刚重建、一帧都还没放过。这时候基准必须是 0，而不是问它要一个"当前值"：
           真机上见过新设备刚建好就报非零，一旦把那一段当起点减掉，之后每个位置都少算这一段，
           表现就是跳转后歌词一直落后于声音，直到下一次跳转才换个数继续错下去。 */
        _posBaseBytes = fresh ? 0L : DeviceBytes();
        _posBaseTime = t < TimeSpan.Zero ? TimeSpan.Zero : t;
        _posBaseValid = _out != null;
    }

    public TimeSpan Position
    {
        get
        {
            if (_reader == null) return TimeSpan.Zero;

            var fmt = _out?.OutputWaveFormat;
            if (_out == null || fmt == null || fmt.AverageBytesPerSecond <= 0 || !_posBaseValid)
                return Clamp(_reader.CurrentTime - TimeSpan.FromMilliseconds(LatencyMs));

            var devBytes = DeviceBytes();
            var outSec = (devBytes - _posBaseBytes) / (double)fmt.AverageBytesPerSecond;
            if (outSec < 0) outSec = 0;

            // 输出时长 × 倍速 = 源时间（时间拉伸和移调都不改变这个关系）
            return Clamp(_posBaseTime + TimeSpan.FromSeconds(outSec * _rate));
        }
    }

    private TimeSpan Clamp(TimeSpan t)
    {
        if (t < TimeSpan.Zero) return TimeSpan.Zero;
        var dur = _reader?.TotalTime ?? TimeSpan.Zero;
        return t > dur ? dur : t;
    }

    public TimeSpan Duration => _reader?.TotalTime ?? TimeSpan.Zero;

    public bool IsPlaying => _out?.PlaybackState == PlaybackState.Playing;

    /// <summary>用户希望它在放（Play 过且没 Pause）。设备重建的瞬间 IsPlaying 会短暂假，靠这个判断。</summary>
    public bool WantsPlay => _wantPlay;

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