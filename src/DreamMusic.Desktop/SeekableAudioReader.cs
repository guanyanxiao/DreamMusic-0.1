using CSCore;
using CSCore.Codecs.FLAC;
using NAudio.Wave;
using NLayer;
using NAudioWaveFormat = NAudio.Wave.WaveFormat;

namespace DreamMusic.Desktop;

/// <summary>
/// 可精确跳转的解码源，drop-in 替换 AudioFileReader。
/// 背景：AudioFileReader 对 flac/mp3/m4a 走 Windows Media Foundation，而本机 MF 的
/// SetCurrentPosition 返回 S_OK 却不动/落偏（冷态落 0、热态落偏 +1.4s），
/// 表现为续播声音从头唱、跳转后声音领先歌词数秒。这里换成样本级精确的托管解码器：
///   flac → CSCore FlacFile（libFLAC 的 C# 移植，seek 逐字节精确）
///   mp3  → NLayer MpegFile（seek 到帧边界，误差 ≤ 一帧 ~26ms）
///   wav/其他 → 仍走 AudioFileReader（wav 不经 MF，seek 本就精确）
/// 对外暴露与 AudioFileReader 相同的 CurrentTime/TotalTime/Position/Length/WaveFormat/Read 表面，
/// 播放器其余部分（输出链/位置基准/倍速）零改动。
/// </summary>
public sealed class SeekableAudioReader : WaveStream, ISampleProvider
{
    private readonly FlacFile? _flac;
    private readonly ISampleSource? _flacSamples;
    private readonly MpegFile? _mp3;
    private readonly AudioFileReader? _fallback;

    public SeekableAudioReader(string path)
    {
        var ext = Path.GetExtension(path).ToLowerInvariant();
        if (ext == ".flac")
        {
            _flac = new FlacFile(path);
            _flacSamples = _flac.ToSampleSource();
            WaveFormat = NAudioWaveFormat.CreateIeeeFloatWaveFormat(_flac.WaveFormat.SampleRate, _flac.WaveFormat.Channels);
        }
        else if (ext == ".mp3")
        {
            _mp3 = new MpegFile(path);
            WaveFormat = NAudioWaveFormat.CreateIeeeFloatWaveFormat(_mp3.SampleRate, _mp3.Channels);
        }
        else
        {
            _fallback = new AudioFileReader(path);
            WaveFormat = _fallback.WaveFormat;
        }
    }

    public override NAudioWaveFormat WaveFormat { get; }

    public override long Length => (long)(TotalTime.TotalSeconds * WaveFormat.AverageBytesPerSecond);

    public override long Position
    {
        get => (long)(CurrentTime.TotalSeconds * WaveFormat.AverageBytesPerSecond);
        set => CurrentTime = TimeSpan.FromSeconds(value / (double)WaveFormat.AverageBytesPerSecond);
    }

    public override TimeSpan TotalTime
    {
        get
        {
            if (_flac != null) return TimeSpan.FromSeconds(_flac.Length / (double)_flac.WaveFormat.BytesPerSecond);
            if (_mp3 != null) return _mp3.Duration;
            return _fallback!.TotalTime;
        }
    }

    public override TimeSpan CurrentTime
    {
        get
        {
            if (_flac != null) return TimeSpan.FromSeconds(_flac.Position / (double)_flac.WaveFormat.BytesPerSecond);
            if (_mp3 != null) return _mp3.Time;
            return _fallback!.CurrentTime;
        }
        set
        {
            if (_flac != null) _flac.Position = (long)(value.TotalSeconds * _flac.WaveFormat.BytesPerSecond);
            else if (_mp3 != null) _mp3.Time = value;
            else _fallback!.CurrentTime = value;
        }
    }

    public int Read(float[] buffer, int offset, int count)
    {
        if (_flacSamples != null) return _flacSamples.Read(buffer, offset, count);
        if (_mp3 != null) return _mp3.ReadSamples(buffer, offset, count);
        return _fallback!.Read(buffer, offset, count);
    }

    public override int Read(byte[] buffer, int offset, int count)
    {
        // WaveStream 抽象成员；本类只以 ISampleProvider 身份进输出链，字节路径不用。
        var f = new float[count / 4];
        int n = Read(f, 0, f.Length);
        Buffer.BlockCopy(f, 0, buffer, offset, n * 4);
        return n * 4;
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _flacSamples?.Dispose();
            _flac?.Dispose();
            _mp3?.Dispose();
            _fallback?.Dispose();
        }
        base.Dispose(disposing);
    }
}