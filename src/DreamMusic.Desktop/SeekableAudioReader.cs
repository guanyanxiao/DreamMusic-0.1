using CSCore;
using CSCore.Codecs.FLAC;
using DreamMusic.Core;
using NAudio.Wave;
using NLayer;
using NAudioWaveFormat = NAudio.Wave.WaveFormat;

namespace DreamMusic.Desktop;

/// <summary>
/// 可精确跳转的解码源，drop-in 替换 AudioFileReader。
/// 背景：AudioFileReader 对 flac/mp3/m4a 走 Windows Media Foundation，而本机 MF 的
/// SetCurrentPosition 返回 S_OK 却不动/落偏（冷态落 0、热态落偏 +1.4s），
/// 表现为续播声音从头唱、跳转后声音领先歌词数秒。
/// 解码优先级：
///   audiodec（WAV/FLAC/MP3，seek 采样精确、MP3 已裁 LAME delay/padding）
///   → 兜底仍是原来的托管解码器：flac → CSCore FlacFile、mp3 → NLayer MpegFile、其余 → AudioFileReader
/// 对外暴露与 AudioFileReader 相同的 CurrentTime/TotalTime/Position/Length/WaveFormat/Read 表面，
/// 播放器其余部分（输出链/位置基准/倍速）零改动。
/// </summary>
public sealed class SeekableAudioReader : WaveStream, ISampleProvider
{
    /* 解码器明确规定不得并发使用，而 WaveOut 的读线程与 UI 的 seek 是两个线程：
       用一把锁把 audiodec 的调用串起来，避免拖动进度条和读取撞在一起把实例打成 poisoned。 */
    private readonly object _gate = new();
    private readonly AudioDecoder? _decoder;
    private readonly FlacFile? _flac;
    private readonly ISampleSource? _flacSamples;
    private readonly MpegFile? _mp3;
    private readonly AudioFileReader? _fallback;

    public SeekableAudioReader(string path)
    {
        // 先交给 audiodec。它认不出的格式（ogg、非 ADTS 的 aac、m4a）会抛 Unsupported；
        // 拿不到总长度的 mp3（无 Xing/VBRI）也退回 NLayer——那条路径本来就能报时长，
        // 不能因为换了引擎让进度条失去总长。
        try
        {
            var decoder = AudioDecoder.OpenFile(path);
            if (decoder.TotalFrames > 0)
            {
                _decoder = decoder;
                WaveFormat = NAudioWaveFormat.CreateIeeeFloatWaveFormat(decoder.SampleRate, decoder.Channels);
                return;
            }

            decoder.Dispose();
        }
        catch (AudioDecodeException)
        {
            // 落到下面的原有分支
        }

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
            if (_decoder != null) return TimeSpan.FromSeconds(_decoder.TotalFrames!.Value / (double)_decoder.SampleRate);
            if (_flac != null) return TimeSpan.FromSeconds(_flac.Length / (double)_flac.WaveFormat.BytesPerSecond);
            if (_mp3 != null) return _mp3.Duration;
            return _fallback!.TotalTime;
        }
    }

    public override TimeSpan CurrentTime
    {
        get
        {
            if (_decoder != null)
            {
                lock (_gate) return TimeSpan.FromSeconds(_decoder.Position / (double)_decoder.SampleRate);
            }
            if (_flac != null) return TimeSpan.FromSeconds(_flac.Position / (double)_flac.WaveFormat.BytesPerSecond);
            if (_mp3 != null) return _mp3.Time;
            return _fallback!.CurrentTime;
        }
        set
        {
            // seek 返回的是实际落点而不是估算值，跳完位置以它为准，不再自己换算一遍
            if (_decoder != null)
            {
                lock (_gate) _decoder.Seek((long)Math.Round(value.TotalSeconds * _decoder.SampleRate));
            }
            else if (_flac != null) _flac.Position = (long)(value.TotalSeconds * _flac.WaveFormat.BytesPerSecond);
            else if (_mp3 != null) _mp3.Time = value;
            else _fallback!.CurrentTime = value;
        }
    }

    public int Read(float[] buffer, int offset, int count)
    {
        if (_decoder != null)
        {
            lock (_gate) return _decoder.ReadFloat(buffer.AsSpan(offset, count));
        }
        if (_flacSamples != null) return _flacSamples.Read(buffer, offset, count);
        if (_mp3 != null) return _mp3.ReadSamples(buffer, offset, count);
        return _fallback!.Read(buffer, offset, count);
    }

    public override int Read(byte[] buffer, int offset, int count)
    {
        // WaveStream 抽象成员；本类只以 ISampleProvider 身份进输出链，字节路径不用。
        count &= ~3;
        var f = new float[count / 4];
        int n = Read(f, 0, f.Length);
        Buffer.BlockCopy(f, 0, buffer, offset, n * 4);
        return n * 4;
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            if (_decoder != null)
            {
                lock (_gate) _decoder.Dispose();
            }
            _flacSamples?.Dispose();
            _flac?.Dispose();
            _mp3?.Dispose();
            _fallback?.Dispose();
        }
        base.Dispose(disposing);
    }
}
